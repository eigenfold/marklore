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
    AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase, Entity, EntityInputHandler, FocusHandle, Hsla, KeyBinding,
    ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ScrollEvent, UTF16Selection, Window, actions, canvas, div, list, px,
};
use marklore_core::edit::{ATOM, Caret, Flat, Landing, Step, TextPath};
use marklore_core::select::ordered;
use marklore_core::formula::{has_source, map_offset, picked};
use marklore_core::{Block, Document, Inline, ListItem, RawKind};

use crate::textblock::{BlockLayout, Formulas, TextBlock, TextStyle};

#[path = "editor_clipboard.rs"]
mod clipboard;
pub(crate) use clipboard::*;

#[path = "editor_outline_step.rs"]
mod outline_step;
pub(crate) use outline_step::*;

#[path = "editor_savebase.rs"]
mod savebase;
use savebase::SaveBaseline;
#[cfg(test)]
#[path = "editor_state_tests.rs"]
pub(crate) mod state_tests;

#[path = "editor_events.rs"]
mod events;
pub(crate) use events::*;

#[path = "hitmap.rs"]
pub(crate) mod hitmap;
#[cfg(test)]
pub(crate) use hitmap::is_preview_hit_stale;
pub(crate) use hitmap::is_preview_paint_stale;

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
    reveal_tries: u8,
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
    autoscroll_task: Option<gpui::Task<()>>,
    /// The IME composition in the caret's block.
    pub marked: Option<Range<usize>>,
    composition_before: Option<Composition>,
    /// Every text block painted in the last frame, where and as laid out
    /// (scripts find text on screen with it).
    pub painted: std::collections::HashMap<TextPath, (Bounds<Pixels>, Rc<BlockLayout>)>,
    /// `doc_rev` that `painted` and the preview hit maps belong to (`u64::MAX` while painting).
    pub(crate) painted_doc_rev: u64,
    /// Layout and bounds of the caret's block as last painted.
    pub active: Option<(Bounds<Pixels>, Rc<BlockLayout>)>,
    pub formulas: Formulas,
    pub(crate) images: Entity<crate::images::ImageStore>,
    pub(crate) viewport_h: f32,
    pub(crate) list_layout_h: Rc<std::cell::Cell<f32>>,
    pub(crate) last_vp_w: f32,
    last_list_w: f32,
    pub style: TextStyle,
    pub editable: bool,
    /// Unsaved edits. Written only here, through the save-baseline methods (`set_dirty`,
    /// `refresh_dirty`, ...), as is `doc_rev`; `pub(crate)` for readers only (arch-check `foreign-write`).
    pub(crate) dirty: bool,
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
    pub zoom_pct: u16,
    settings_path: PathBuf,
    pub zoom_pin: Option<Pixels>,
    zoom_pin_tries: u8,
    pub(crate) doc_rev: u64,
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
    /// Still `pub(crate)` because `export_ui.rs` and `tabbar_ext.rs` (other branches) write it directly.
    pub(crate) shell_modal_open: bool,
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
    /// Legacy shim for `script/tabs.rs` (another branch); delegates via `cx.defer` to `EditorEvent::OpenNote`.
    pub(crate) on_open_note: Option<Rc<dyn Fn(PathBuf, Option<String>, &mut Window, &mut App)>>,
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
    pending_heading: Option<String>,
    pub(crate) heading_refine: Option<(TextPath, u8)>,
    pub(crate) stored_marks: Option<marklore_core::Marks>,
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
    /// Legacy shim for `indexview/actions.rs` (another branch); delegates via `cx.defer` to `EditorEvent::RevealFolder`.
    pub(crate) on_reveal_folder: Option<Rc<dyn Fn(PathBuf, &mut Window, &mut App)>>,
    pub(crate) breadcrumb: crate::breadcrumb::BreadcrumbState,
    pub(crate) outline_target: Option<OutlineJump>,
    last_show_breadcrumb: bool,
    last_cjk_emphasis: bool,
    /// The full-window diagram viewer, when open (`diagram_view.rs`).
    pub(crate) diagram_viewer: Option<crate::diagram_view::Viewer>,
    /// Read, Edit or Source, and the folds of Read mode (`modes.rs`).
    pub(crate) modes: crate::modes::ModeState,
    source_list: Option<(gpui::EntityId, ListState)>,
    pending_index_scroll: Option<(usize, f32)>,
    pub(crate) footnotes: std::sync::Arc<marklore_core::footnotes::FootnoteIndex>,
    pub(crate) footnotes_rev: u64,
    pub(crate) raw_block_open: Option<TextPath>,
    sel_edge: crate::quoteedit::SelEdge,
    pub(crate) footnote_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub(crate) index_view: Option<crate::indexview::IndexViewState>,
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
    pub fn new(
        file: PathBuf,
        style: TextStyle,
        backend: &'static str,
        zoom_pct: u16,
        settings_path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Editor {
        let src = std::fs::read_to_string(&file).unwrap_or_default();
        Self::from_text(file, src, None, style, backend, zoom_pct, settings_path, cx)
    }

    pub(crate) fn from_text(
        file: PathBuf, src: String, library_root: Option<PathBuf>, style: TextStyle, backend: &'static str,
        zoom_pct: u16, settings_path: PathBuf, cx: &mut Context<Self>,
    ) -> Editor {
        let (doc, diff_offsets, round_trip_ok) = Self::open_checked_doc(&file, &src);
        let modes = crate::diffview::opening_checked(round_trip_ok, &src, diff_offsets.is_some());
        let editable = diff_offsets.is_none() && doc.editable();
        let first_text = doc.first_text_path();
        let initial_path = first_text
            .clone()
            .or_else(|| (0..doc.blocks.len()).find_map(|b| doc.places_in(b).into_iter().next()))
            .unwrap_or(TextPath::top(0));
        let caret = Caret { path: initial_path, at: 0 };
        let block_refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let font_px = f32::from(style.size);
        let places_settings_rev = crate::settings::revision();
        let (places_cache, places) = crate::sections::PlacesCache::init(&doc.blocks, font_px, places_settings_rev);
        let col_w = crate::settings::current().column_width_px(font_px);
        let hints = crate::sections::estimate_block_heights(
            &block_refs,
            &places,
            font_px,
            style.line_height,
            col_w,
            editable,
        );
        let list = crate::scrollbar::with_item_height_hints(
            ListState::new(doc.blocks.len(), ListAlignment::Top, px(crate::scrollbar::OVERDRAW))
                // Every block measured soon after opening, as Electron lays out
                // the whole note: the scrollbar then stays where the page is.
                .measure_in_idle_frames(),
            hints,
        );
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
        let footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&doc));
        let bc_title = marklore_core::breadcrumb::leading_h1_title(&doc);
        let bc_data = library_root.as_deref().and_then(|root| {
            marklore_core::breadcrumb::plain_breadcrumb_for_note(
                std::slice::from_ref(&root.to_path_buf()),
                &file,
                bc_title.as_deref(),
            )
        });
        let initial_gap = (editable && first_text.is_none() && doc.has_frontmatter())
            .then(|| (TextPath::top(0), true));
        let initial_index_view = (diff_offsets.is_none() && crate::indexview::is_index_file(&file))
            .then(crate::indexview::IndexViewState::new);
        let undo = crate::undo::UndoLog::with_fresh_doc(&doc, diff_offsets.is_none(), 1);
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
            autoscroll_task: None,
            reveal: 0,
            reveal_tries: 0,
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
            last_vp_w: 0.0,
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
            zoom_pct,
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
            on_open_note: None,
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
            pending_heading: None,
            heading_refine: None,
            stored_marks: None,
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
            on_reveal_folder: None,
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
            raw_block_open: None,
            sel_edge: Default::default(),
            footnote_bounds: Default::default(),
            index_view: initial_index_view,
            locate: None,
            drag: Default::default(),
            last_post_img_state: (false, 0),
        };
        ed.modes_opened(cx);
        #[cfg(feature = "shot")]
        {
            let editor_id = cx.entity_id();
            cx.on_release(move |_, _| crate::diagram_view::clear_editor_paint_state(editor_id))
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
        if self.is_diff() || self.has_active_input(cx) {
            return marklore_core::treeops::AppliedDraftPatch {
                text: if self.is_diff() { self.saved_text().clone() } else { self.file_text() },
                applied_edits: Vec::new(),
                skipped_conflicts: if self.is_diff() { 0 } else { patch.edits.len() },
            };
        }
        if !self.modes.is_source() && !self.modes.sync_echo_guard.get() {
            self.commit_pending_source(cx);
        }
        let live_text = self.file_text();
        let applied = marklore_core::treeops::apply_draft_patch_preserving_edits(&live_text, patch);
        if applied.applied_edits.is_empty() {
            return applied;
        }
        if self.modes.is_source()
            && let Some(src) = self.modes.source.clone()
        {
            src.update(cx, |s, cx| s.apply_text_edits(&applied.applied_edits, cx));
            let mut old_doc = std::mem::replace(&mut self.doc, Self::open_doc_for_file(&self.file, &applied.text));
            self.undo.materialize_raw_text(&mut old_doc);
            self.caret = sanitize_caret(&self.doc, self.caret.clone());
            self.anchor = None;
            self.editable = self.rich_active();
            self.bump_rev();
            self.undo.init_shadow(&self.doc, true, self.doc_rev);
            self.refresh_dirty(&applied.text);
            self.modes.source_synced(self.doc_rev);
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
        self.drop_math_pop();
        if !from_source {
            self.checkpoint_isolated();
        }
        let (new_doc, next_diff) = self.open_reader_doc(text);
        self.diff_offsets = next_diff;
        let mut old = std::mem::replace(&mut self.doc, new_doc);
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
        self.caret = sanitize_caret(&self.doc, self.caret.clone());
        self.dragging = false;
        self.anchor = None;
        self.marked = None;
        self.composition_before = None;
        self.stored_marks = None;
        let hi = (old.blocks.len() - tail).max(lo + 1);
        let prev_rev = self.bump_rev();
        self.undo.materialize_raw_text(&mut old);
        if from_source {
            self.undo.follow_rev(prev_rev, self.doc_rev);
        }
        self.undo.init_shadow(&self.doc, true, self.doc_rev);
        if self.is_diff() || self.modes.verbatim.is_some() {
            self.refresh_dirty(text);
        } else {
            self.refresh_dirty(&self.doc.save());
        }
        self.active = None;
        self.upstream = false;
        self.sync_list_after_replace(lo, hi, tail);
        self.settle();
        self.modes_text_applied(text, cx);
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn set_note_peek(&mut self, peek: Entity<crate::linkpreview::NotePeek>) { self.note_peek = Some(peek); }
    pub(crate) fn note_peek(&self) -> Option<&Entity<crate::linkpreview::NotePeek>> { self.note_peek.as_ref() }
    pub(crate) fn leave_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_source_composition(cx);
        self.close_editing_tools(window, cx);
        self.close_ctx_menu(false, window, cx);
        self.close_breadcrumb_menu(cx);
        self.close_link_box(false, window, cx);
        self.close_backlinks_card(cx);
        self.close_repair_dialog(window, cx);
        self.dismiss_link_preview(false, cx);
        self.close_color_picker(false, window, cx);
        self.commit_prop_edit(false, window, cx);
        if self.close_frontmatter_source_quiet() {
            cx.notify();
        }
        self.close_open_block_editors();
        self.close_all_open_inlines();
        self.close_dialog(window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.clear_image_drop_state(cx);
        self.stored_marks = None;
        self.quote_gap = None;
        self.block_gap = None;
        if self.bubble.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.bubble.clear_shown();
        self.dragging = false;
        self.autoscroll = None;
        self.autoscroll_task = None;
        self.outline_target = None;
        self.outline_dirty = true;
        self.smooth_scroll.cancel();
        self.scrollbar.cancel(&self.list);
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

    pub(crate) fn set_pending_heading(&mut self, anchor: String) {
        self.pending_heading = Some(anchor);
    }

    pub(crate) fn clear_pending_heading(&mut self) {
        self.pending_heading = None;
    }

    pub(crate) fn take_pending_heading(&mut self) -> Option<String> {
        self.pending_heading.take()
    }

    pub(crate) fn has_pending_heading(&self) -> bool {
        self.pending_heading.is_some()
    }

    pub(crate) fn set_shell_modal_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.shell_modal_open = open;
        cx.notify();
    }

    pub(crate) fn begin_shell_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_tab(window, cx);
        self.shell_modal_open = true;
        cx.notify();
    }

    pub(crate) fn has_l3_modal(&self) -> bool {
        self.shell_modal_open
            || self.modal_dialog.is_some()
            || self.backlinks.repair_dialog.is_some()
            || self.toolbar.form.is_some()
    }

    pub(crate) fn open_dialog(&mut self, dlg: crate::dialog::ModalDialog, window: &mut Window, cx: &mut Context<Self>) {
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

    pub fn set_zoom(&mut self, next: u16, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = next.clamp(crate::ZOOM_MIN, crate::ZOOM_MAX);
        if clamped == self.zoom_pct {
            return;
        }
        let view = self.list.viewport_bounds();
        let pin = self.active.as_ref().and_then(|(b, lay)| {
            let y = b.origin.y + lay.caret_rect(self.caret.at, self.upstream).origin.y;
            let rel = y - view.origin.y;
            (view.size.height > px(0.0) && rel >= px(0.0) && rel <= view.size.height).then_some(rel)
        });
        self.zoom_pct = clamped;
        let vp_w = f32::from(window.viewport_size().width);
        self.last_vp_w = vp_w;
        self.style.size = px(crate::settings::note_size_px(
            crate::settings::current().typeface,
            clamped,
            vp_w,
        ));
        if let Err(e) = crate::save_zoom(&self.settings_path, clamped) {
            self.show_toast(marklore_core::i18n::tf!("保存设置失败：{e}", e => e), cx);
        }
        self.active = None;
        self.places.clear();
        self.places_cache.invalidate();
        self.places_rev = 0;
        self.outline_target = None;
        self.outline_dirty = true;
        self.smooth_scroll.cancel();
        self.scrollbar.cancel(&self.list);
        self.list.remeasure();
        self.zoom_pin = pin;
        self.zoom_pin_tries = 0;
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
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) {
        self.zoom_pct = s.zoom;
        self.last_vp_w = viewport_w;
        let p = crate::theme::palette();
        crate::theme::apply_to_text_style(&mut self.style, p);
        crate::settings::apply_to_text_style(&mut self.style, s, dpr, viewport_w, cx);
        self.active = None;
        self.find_input.update(cx, |_, cx| cx.notify());
        self.link_input.update(cx, |_, cx| cx.notify());
        self.color_input.update(cx, |_, cx| cx.notify());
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
            self.places.clear();
            self.places_cache.invalidate();
            self.places_rev = 0;
            self.outline_target = None;
        self.outline_dirty = true;
            self.smooth_scroll.cancel();
            self.scrollbar.cancel(&self.list);
            self.list.remeasure();
        }
        cx.notify();
    }

    fn zoom_by(&mut self, delta: i16, window: &mut Window, cx: &mut Context<Self>) {
        let next = if delta == 0 {
            100
        } else {
            (self.zoom_pct as i16 + delta).clamp(crate::ZOOM_MIN as i16, crate::ZOOM_MAX as i16) as u16
        };
        self.set_zoom(next, window, cx);
    }

    fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(10, window, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(-10, window, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(0, window, cx);
    }

    fn flat(&self) -> Flat {
        self.doc.flat(&self.caret.path).unwrap_or_else(|| Flat::from_inlines(&[]))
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
    /// (`TextBlock::paint`); a block out of view is brought in first, by a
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
        self.reveal_tries = 0;
        let ix = self.block_to_list_item(self.caret.path.block).unwrap_or(self.caret.path.block);
        let off_screen = self.list.item_is_above_viewport(ix) == Some(true) || self.list.item_is_below_viewport(ix) == Some(true);
        if off_screen && self.near_reveal_shift().is_none() {
            self.list.scroll_to_reveal_item(ix);
        }
    }

    /// How far to scroll to show the caret's block when it lies wholly past
    /// the edge of the view but within a view's height of it: its first line
    /// below the view (the caret came down into it), its last line above
    /// (the caret came up), with the margin `TextBlock::paint` keeps. `None`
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
        self.dismiss_link_tooltip(false, cx);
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
        let lo = lo.min(old.saturating_sub(1)).min(new.saturating_sub(1));
        let old_hi = old_hi.clamp(lo + 1, old.max(lo + 1));
        let new_hi = (old_hi + new).saturating_sub(old).max(lo + 1);
        self.finish_edited_doc(lo, old_hi.min(old), new_hi.min(new), cx);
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
        let (lo, old_hi) = self.undo.apply_restore(&mut self.doc, snap.blocks, self.doc_rev);
        self.caret = sanitize_caret(&self.doc, snap.caret);
        self.anchor = snap.anchor.map(|a| sanitize_caret(&self.doc, a));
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
        if self.prop_card.source_open.is_some_and(|b| !self.doc.is_frontmatter(&TextPath::top(b)) || self.caret.path != TextPath::top(b)) {
            self.close_frontmatter_source_quiet();
        }
        if self.editable && self.block_gap.is_none()
            && self.quote_gap.is_none()
            && snap.node_sel.is_none()
            && self.doc.is_local_raw_block(&self.caret.path)
        {
            self.raw_block_open = Some(self.caret.path.clone());
            self.doc.set_open_raw_block(self.raw_block_open.clone());
        } else if self.raw_block_open.as_ref().is_some_and(|p| {
            !matches!(
                self.doc.node(p),
                Some(Block::Raw { kind: marklore_core::RawKind::Other | marklore_core::RawKind::Html, .. })
            ) || self.caret.path != *p
        }) {
            self.clear_raw_block_open();
        } else {
            self.doc.set_open_raw_block(self.raw_block_open.clone());
        }
        self.math_edit.closed_sole = snap
            .node_sel
            .as_ref()
            .and_then(|p| p.as_ref())
            .is_some_and(|p| *p == self.caret.path && self.doc.is_math_display(p));
        self.close_math_quiet();
        self.sync_diagram_open_after_restore(snap.node_sel.is_some());
        self.math_pop = None;
        self.math_edit.pressed = None;
        self.edited_span(lo, old_hi, cx);
        // After `edited_span`, which moves the caret into the head cell.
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
        if self.is_index_view() && self.try_undo_index_rename(window, cx) { return; }
        self.travel(false, cx);
    }

    pub(crate) fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        let raw_top = self.undo.future.last().is_some_and(|s| s.raw_text.is_some());
        if !self.allows_undo_step(raw_top) { return; }
        if self.is_index_view() && self.try_redo_index_rename_guard(cx) { return; }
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
                let cur = self.note_text();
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
        if self.raw_block_open.as_ref().is_some_and(|p| self.caret.path != *p) {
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
        let Some(flat) = self.doc.flat(path) else { return };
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
        let f = self.flat();
        (r.end == f.next(r.start) && matches!(f.atom_at(r.start), Some(Inline::Math { .. }))).then(|| Caret { path: self.caret.path.clone(), at: r.start })
    }

    fn raw_inline_selected(&self) -> Option<Caret> {
        let r = self.sel_in_block()?;
        let f = self.flat();
        (r.end == f.next(r.start) && matches!(f.atom_at(r.start), Some(Inline::Raw { source }) if marklore_core::footnotes::is_any_footnote_ref(source)))
            .then(|| Caret { path: self.caret.path.clone(), at: r.start })
    }
}

pub(crate) fn clamp_char_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

pub(crate) fn sanitize_caret(doc: &Document, mut caret: Caret) -> Caret {
    if let Some(flat) = doc.flat(&caret.path) {
        caret.at = clamp_char_boundary(&flat.text, caret.at);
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
        Caret { path: prev.path.clone(), at: clamp_char_boundary(&f.text, prev.at) }
    } else {
        Caret { path: doc.first_text_path().unwrap_or(TextPath::top(0)), at: 0 }
    }
}

fn resolve_nav_caret(doc: &Document, anchor: &crate::history::NavAnchor) -> Option<Caret> {
    let p = anchor.caret_path.as_ref()?;
    let f = doc.flat(p)?;
    Some(Caret { path: p.clone(), at: clamp_char_boundary(&f.text, anchor.caret_at) })
}

fn clamp_scroll_offset(block: usize, offset_y: f32, item_count: usize) -> Option<gpui::ListOffset> {
    (item_count > 0).then(|| gpui::ListOffset {
        item_ix: block.min(item_count - 1),
        offset_in_item: px(offset_y),
    })
}

#[allow(clippy::too_many_arguments)]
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

/// Across a press's own edit, keep a hit only outside the affected path
/// range and while the live path still holds the painted text.
pub(crate) fn caret_path_kept(doc: &Document, change: Option<&Range<usize>>, path: &TextPath, text: &str) -> bool {
    change.is_some_and(|paths| !paths.contains(&path.block)) && doc.flat(path).is_some_and(|f| f.text == text)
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
    #[allow(dead_code)]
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

    #[allow(clippy::too_many_arguments)]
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
        let caret = sanitize_caret(&self.doc, caret);
        let formula = formula.filter(|&at| {
            self.doc.flat(&caret.path).is_some_and(|f| {
                at < f.text.len() && f.text.is_char_boundary(at) && f.atom_at(at).is_some()
            })
        });
        self.clear_index_focus();
        self.clear_pointer_competing_scroll();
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
            && self.doc.raw_html_slot(&caret.path).is_none()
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
                    .doc
                    .flat(&start.path)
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
                    && self.heading_refine.is_none()
                    && (self.doc.raw_html_slot(&caret.path).is_some()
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
    pub fn select_unit(&mut self, caret: Caret, word: bool, cx: &mut Context<Self>) {
        let caret = sanitize_caret(&self.doc, caret);
        let text = self.doc.flat(&caret.path).map(|f| f.text).unwrap_or_default();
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
        let caret = sanitize_caret(&self.doc, caret);
        let text = self.doc.flat(&caret.path).map(|f| f.text).unwrap_or_default();
        let r = if word { crate::words::word_at(&text, caret.at) } else { 0..text.len() };
        let start = Caret { path: caret.path.clone(), at: r.start };
        let end = Caret { path: caret.path, at: r.end };
        self.move_to_opts(start.clone(), false, false, false, cx);
        self.move_to_opts(end.clone(), false, true, false, cx);
        self.pressed = Some(crate::quoteedit::PressedRange::unit(start, end, press_pos));
    }

    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_dragging = self.dragging;
        self.dragging = false;
        self.cells.press = None;
        self.autoscroll = None;
        self.autoscroll_task = None;
        self.drag.last_pos = None;
        self.drag.follows_page = false;
        self.drag.gap_origin = None;
        self.drag.before_draw = None;
        self.drag.pending_drag_sample = None;
        if self.release_atom_press(window, cx) {
            return;
        }
        // A formula or footnote ref clicked, not dragged from: popover or in-place source.
        if let Some(crate::quoteedit::PressedRange { start: s, moved: false, open_on_release: true, .. }) = self.pressed.take() {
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
                && let Some((raw_path, _, info)) = self.doc.raw_html_slot_info(&s.path)
            {
                if !self.editable {
                    if let Some((detail_ix, default_open)) = info.details_summary {
                        self.toggle_html_details(&raw_path, detail_ix, default_open, cx);
                        return;
                    }
                } else if self.doc.is_raw_html_block(&raw_path) {
                    self.open_raw_block(raw_path, window, cx);
                    return;
                }
            }
        }
        if was_dragging && self.sel().is_some() {
            cx.notify();
        }
    }

    /// The pointer moved with a drag going on: past the top or bottom of the
    /// view, scroll that way (as a browser does) until it comes back.
    pub(crate) fn drag_move(&mut self, ev: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        if ev.pressed_button != Some(MouseButton::Left) {
            self.autoscroll = None;
            return;
        }
        self.note_drag_position(ev, cx);
        let view = self.effective_drag_viewport();
        let y = ev.position.y;
        if y >= view.top() && y < view.bottom() {
            self.autoscroll = None;
            self.drag.pending_drag_sample = None;
            self.drag_pointer_in_viewport(ev.position, window, cx);
            return;
        }
        if !self.dragging {
            return;
        }
        self.flush_drag_move(cx);
        self.autoscroll = Some(ev.position);
        if self.smooth_scroll.is_animating() {
            self.smooth_scroll.cancel();
        }
        if self.autoscroll_task.is_none() {
            self.autoscroll_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                    let go = this.update(cx, |e, cx| e.autoscroll_step(cx)).unwrap_or(false);
                    if !go {
                        break;
                    }
                }
            }));
        }
    }

    /// One frame of autoscroll: scroll by how far the pointer is outside,
    /// then schedule post-paint selection extension against the presented frame.
    fn autoscroll_step(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pos) = self.autoscroll.filter(|_| self.dragging) else {
            self.autoscroll_task = None;
            return false;
        };
        let view = self.effective_drag_viewport();
        if view.size.height <= px(0.0) || (pos.y >= view.top() && pos.y < view.bottom()) {
            self.autoscroll = None;
            self.autoscroll_task = None;
            return false;
        }
        let up = pos.y < view.top();
        let out = if up { pos.y - view.top() } else { pos.y - view.bottom() };
        let step = (f32::from(out) / 3.0).clamp(-60.0, 60.0);
        let step = if up { step.min(-2.0) } else { step.max(2.0) };
        self.outline_target = None;
        self.outline_dirty = true;
        if self.smooth_scroll.is_animating() {
            self.smooth_scroll.cancel();
        }
        let before_top = self.list.logical_scroll_top();
        // A note that fits has no end to be scrolled to (`None`).
        let (_, content, shown) = self.list.estimated_scroll_metrics();
        let already_clamped = (up && before_top.item_ix == 0 && before_top.offset_in_item <= px(0.0))
            || (!up && (content <= shown || self.list.is_scrolled_to_end() == Some(true)));
        if already_clamped {
            self.drag.pending_drag_sample = Some(pos);
            cx.notify();
            self.autoscroll = None;
            self.autoscroll_task = None;
            return false;
        }
        self.list.scroll_by(px(step));
        let after_top = self.list.logical_scroll_top();
        let at_clamp = (up && after_top.item_ix == 0 && after_top.offset_in_item <= px(0.0))
            || (!up && (self.list.is_scrolled_to_end() == Some(true) || after_top.item_ix >= self.list.item_count()))
            || after_top == before_top;
        self.drag.pending_drag_sample = Some(pos);
        cx.notify();
        if at_clamp {
            self.autoscroll = None;
            self.autoscroll_task = None;
            false
        } else {
            true
        }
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

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_delete(cx) { return; }
        self.commit_pending_source(cx);
        self.delete_back(cx)
    }

    pub(crate) fn apply_inline_math(&mut self, cx: &mut Context<Self>) {
        if !self.editable
            || self.marked.is_some()
            || self.modal_dialog.is_some()
            || self.link_box.is_some()
            || self.color_picker.open.is_some()
            || self.node_selection().is_some()
            || self.doc.is_code(&self.caret.path)
            || self.doc.is_frontmatter(&self.caret.path)
            || self.doc.is_local_raw_block(&self.caret.path)
            || self.doc.is_math_display(&self.caret.path)
            || self.touches_raw_html_slot()
        {
            return;
        }
        let (s, e) = self.sel().unwrap_or_else(|| (self.caret.clone(), self.caret.clone()));
        if s.path != e.path {
            return;
        }
        self.stored_marks = None;
        let snap = self.snapshot();
        if s != e && crate::settings::current().formula_edit.inline_uses_popover() {
            if let Some(c) = marklore_core::rules::insert_inline_formula(&mut self.doc, &s, &e) {
                self.edited_span(s.path.block, e.path.block + 1, cx);
                self.open_math_inline(c.path, c.at, Some(snap), cx);
            }
            return;
        }
        if let Some((ns, ne)) = marklore_core::rules::wrap_inline_math(&mut self.doc, &s, &e) {
            self.undo.isolated(snap);
            if ns.path.cell.is_some() {
                let len = self.doc.flat(&ns.path).map_or(0, |f| f.text.len());
                self.anchor = None;
                self.caret = Caret { path: ns.path, at: (s.at + ATOM.len_utf8()).min(len) };
            } else {
                self.open_block = Some(ns.path.block);
                self.anchor = Some(ns);
                self.caret = ne;
            }
            self.edited_span(s.path.block, e.path.block + 1, cx);
        }
    }

    fn delete_back(&mut self, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() || self.delete_selected_node(cx) || self.delete_cells(cx) || self.delete_from_gap(false, cx) {
            return;
        }
        self.stored_marks = None;
        // Beside a formula: the first press selects it whole (Electron's `grab`).
        if self.selection_range().is_none() && self.caret.at > 0 {
            let f = self.flat();
            let prev = f.prev(self.caret.at);
            if f.atom_at(prev).is_some_and(picked) {
                self.anchor = Some(Caret { path: self.caret.path.clone(), at: prev });
                return cx.notify();
            }
        }
        self.checkpoint(Kind::Deleting);
        if self.delete_selection_and_land(cx) {
            return;
        }
        let block = self.caret.path.block;
        if self.caret.at > 0 {
            let f = self.flat();
            let prev = f.prev(self.caret.at);
            self.caret = self.doc.delete_range(&self.caret.path, prev, self.caret.at);
            return self.edited(block, cx);
        }
        self.delete_at_boundary(false, cx);
    }

    /// Backspace at a text block's start, Delete at its end: the edit and
    /// the selection it leaves come together from `delete_at_boundary`.
    fn delete_at_boundary(&mut self, forward: bool, cx: &mut Context<Self>) {
        let block = self.caret.path.block;
        let Some((landing, changed)) = self.doc.delete_at_boundary(&self.caret, forward) else { return };
        let mut node = None;
        let mut closed_math = false;
        match landing {
            Landing::Caret(c) => self.caret = c,
            Landing::Node(p) if self.rule_at(&p) || self.doc.is_math_display(&p) => {
                closed_math = self.doc.is_math_display(&p);
                self.caret = Caret { path: p, at: 0 };
            }
            Landing::Node(p) => node = Some(p),
        }
        self.math_edit.closed_sole = closed_math;
        if changed {
            if self.prop_card.source_open.is_some_and(|b| !self.doc.is_frontmatter(&TextPath::top(b)) || self.caret.path.block != b) {
                self.close_frontmatter_source_quiet();
            }
            if self.raw_block_open.as_ref().is_some_and(|p| !self.doc.is_local_raw_block(p) || self.caret.path != *p) {
                self.clear_raw_block_open();
            }
            if self.math_edit.open.as_ref().is_some_and(|m| !self.doc.is_math_display(m) || self.caret.path != *m) {
                self.close_math_quiet();
            }
            self.sync_open_diagram();
            self.edited(block, cx);
        } else {
            cx.notify();
        }
        if let Some(p) = node {
            self.apply_node_landing(p, cx);
        }
    }

    pub(crate) fn set_node_sel(&mut self, p: Option<TextPath>) {
        self.node_sel = Some((p, self.caret.clone(), self.doc_rev));
    }

    pub(crate) fn clear_node_sel(&mut self) {
        self.node_sel = None;
    }

    /// The block selected whole (a rule or closed display math under the caret
    /// too; `Some(None)`: the whole note), while the caret and the note are as
    /// they were when it was selected. An explicit `node_sel` (Ctrl+A) wins.
    pub(crate) fn node_selection(&self) -> Option<Option<&TextPath>> {
        if let Some((p, caret, rev)) = self.node_sel.as_ref()
            && *caret == self.caret
            && *rev == self.doc_rev
            && self.anchor.is_none()
            && self.block_gap.is_none()
            && self.quote_gap.is_none()
        {
            return Some(p.as_ref());
        }
        if self.rule_selected() || self.closed_math_selected() {
            return Some(Some(&self.caret.path));
        }
        None
    }

    pub(crate) fn node_selected(&self) -> Option<&TextPath> {
        self.node_selection().flatten()
    }

    /// Whether the block at `path` is shaded as selected whole.
    pub(crate) fn node_covers(&self, path: &TextPath) -> bool {
        self.node_selection().is_some_and(|p| p.map_or(path.steps.is_empty(), |p| p == path))
    }

    pub(crate) fn sel_edge(&self) -> &crate::quoteedit::SelEdge {
        &self.sel_edge
    }

    pub(crate) fn sel_edge_mut(&mut self) -> &mut crate::quoteedit::SelEdge {
        &mut self.sel_edge
    }

    /// The caret is on a closed formula or on front matter whose source
    /// editor is not open: typing does not go there.
    pub(crate) fn caret_in_closed_block(&self) -> bool {
        let p = &self.caret.path;
        self.index_row_focused()
            || (self.block_gap.is_none()
                && ((self.doc.is_math_display(p) && !self.is_math_open(p))
                    || (self.doc.is_frontmatter(p) && self.prop_card.source_open != Some(p.block))
                    || (self.doc.is_local_raw_block(p) && self.raw_block_open.as_ref() != Some(p))
                    || matches!(self.doc.node(p), Some(Block::Raw { kind: RawKind::IndexRun, .. }))
                    || self.touches_raw_html_slot()))
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_delete(cx) { return; }
        self.commit_pending_source(cx);
        self.delete_forward(cx)
    }

    fn delete_forward(&mut self, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() || self.delete_selected_node(cx) || self.delete_cells(cx) || self.delete_from_gap(true, cx) {
            return;
        }
        self.stored_marks = None;
        if self.selection_range().is_none() && self.flat().atom_at(self.caret.at).is_some_and(picked) {
            let next = self.flat().next(self.caret.at);
            self.anchor = Some(self.caret.clone());
            self.caret.at = next;
            return cx.notify();
        }
        self.checkpoint(Kind::Deleting);
        if self.delete_selection_and_land(cx) {
            return;
        }
        let block = self.caret.path.block;
        let f = self.flat();
        if self.caret.at < f.text.len() {
            let next = f.next(self.caret.at);
            self.caret = self.doc.delete_range(&self.caret.path, self.caret.at, next);
            return self.edited(block, cx);
        }
        self.delete_at_boundary(true, cx);
    }

    pub(crate) fn rule_at(&self, path: &TextPath) -> bool {
        path.cell.is_none() && matches!(self.doc.node(path), Some(Block::Raw { kind: RawKind::Rule, .. }))
    }

    fn rule_selected(&self) -> bool {
        self.block_gap.is_none() && self.quote_gap.is_none() && self.anchor.is_none() && self.rule_at(&self.caret.path)
    }

    fn closed_math_selected(&self) -> bool {
        self.block_gap.is_none()
            && self.quote_gap.is_none()
            && self.anchor.is_none()
            && self.doc.is_math_display(&self.caret.path)
            && !self.is_math_open(&self.caret.path)
    }

    /// Resolves `node_selection()` into an empty text block (or deletes it),
    /// returning the affected top-level block span `lo..old_hi` without touching undo.
    pub(crate) fn take_node_selection(&mut self, mode: NodeEdit) -> Option<(usize, usize)> {
        let here = self.node_selection().map(|p| p.cloned())?;
        self.node_sel = None;
        self.anchor = None;
        self.active = None;
        self.cells.sel = None;
        self.stored_marks = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.math_edit.closed_sole = false;
        self.close_open_block_editors();
        self.math_pop = None;
        let Some(here) = here else {
            let block = match self.doc.blocks.first().map(|e| &e.block) {
                Some(Block::Heading { level, .. }) if matches!(mode, NodeEdit::ReplaceInline) => {
                    Block::Heading { level: *level, content: Vec::new() }
                }
                _ => Block::empty_paragraph(),
            };
            let old = std::mem::replace(&mut self.doc.blocks, vec![marklore_core::Entry { block, origin: None }]);
            self.caret = Caret { path: TextPath::top(0), at: 0 };
            return Some((0, old.len()));
        };
        let old_len = self.doc.blocks.len();
        if matches!(mode, NodeEdit::Delete) {
            match self.doc.delete_node(&here) {
                Some(Landing::Caret(c)) => self.caret = c,
                Some(Landing::Node(np)) => {
                    self.caret = Caret { path: np.clone(), at: 0 };
                    self.math_edit.closed_sole = self.doc.is_math_display(&np);
                    if !self.rule_at(&np) && !self.doc.is_math_display(&np) {
                        self.set_node_sel(Some(np));
                    }
                }
                None => {
                    let path = self.doc.text_paths().into_iter().next().unwrap_or(TextPath::top(0));
                    if self.doc.flat(&path).is_none() {
                        self.block_gap = Some((path.clone(), true));
                    }
                    self.caret = Caret { path, at: 0 };
                }
            }
            return Some((here.block.min(self.doc.blocks.len().saturating_sub(1)), old_len));
        }
        self.caret = self.doc.clear_node(&here);
        Some((here.block, here.block + 1))
    }

    fn delete_selected_node(&mut self, cx: &mut Context<Self>) -> bool {
        if self.node_selection().is_none() {
            return false;
        }
        self.checkpoint_isolated();
        let Some((lo, hi)) = self.take_node_selection(NodeEdit::Delete) else {
            return false;
        };
        let landed_node = self.node_sel.as_ref().and_then(|(p, ..)| p.clone());
        self.edited_span(lo, hi, cx);
        if let Some(np) = landed_node {
            self.apply_node_landing(np, cx);
        }
        true
    }

    /// Ctrl+Backspace, Ctrl+Delete: to the word boundary before or after; at
    /// the block's edge, as Backspace or Delete.
    fn delete_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() || self.delete_selected_node(cx) || self.delete_cells(cx) {
            return;
        }
        if self.block_gap.is_some() || (self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path)) {
            return if forward { self.delete_forward(cx) } else { self.delete_back(cx) };
        }
        self.stored_marks = None;
        self.checkpoint(Kind::Other);
        if self.selection_range().is_none() {
            let text = self.flat().text;
            let at = self.caret.at;
            let to = if forward { crate::words::word_right(&text, at) } else { crate::words::word_left(&text, at) };
            if to == at {
                return if forward { self.delete_forward(cx) } else { self.delete_back(cx) };
            }
            self.anchor = Some(Caret { path: self.caret.path.clone(), at: to });
        }
        self.delete_selection_and_land(cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_word(false, cx)
    }
    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_word(true, cx)
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_enter(window, cx) { return; }
        self.commit_pending_source(cx);
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() {
            return;
        }
        self.stored_marks = None;
        if let Some(np) = self.node_selection() {
            match np.cloned() {
                None => {
                    self.checkpoint_isolated();
                    let Some((lo, hi)) = self.take_node_selection(NodeEdit::ReplaceBlock) else { return };
                    self.caret = self.doc.enter(&self.caret);
                    return self.edited_span(lo, hi, cx);
                }
                Some(path) if self.doc.is_math_display(&path) && !self.is_math_open(&path) => {
                    if crate::settings::current().formula_edit.display_uses_popover() {
                        self.open_math_display(path, None, cx);
                    } else {
                        self.open_math_block(path, true, cx);
                    }
                    return;
                }
                Some(path) if self.is_diagram_atom(&path) => {
                    return self.open_diagram_source(&path, window, cx);
                }
                Some(path) if self.doc.is_local_raw_block(&path) => {
                    return self.open_raw_block(path, window, cx);
                }
                Some(path) => {
                    let after = self.doc.sibling_block(&path, false).is_some() || self.doc.sibling_block(&path, true).is_none();
                    self.node_sel = None;
                    self.checkpoint_isolated();
                    self.caret = self.doc.insert_paragraph_beside_block(&path, after);
                    return self.edited_span(path.block, path.block + 1, cx);
                }
            }
        }
        if let Some(gblock) = self.materialize_quote_gap().or_else(|| self.materialize_block_gap()) {
            return self.edited(gblock, cx);
        }
        // On a formula selected whole: opened (popover or in-place source).
        if let Some(c) = self.formula_selected() {
            if crate::settings::current().formula_edit.inline_uses_popover() {
                self.open_math_inline(c.path, c.at, None, cx);
            } else {
                self.open_formula(c.path, c.at, true, cx);
            }
            return;
        }
        if let Some(c) = self.raw_inline_selected() {
            self.open_raw_inline(c.path, c.at, cx);
            return;
        }
        self.leave_cells_for(false);
        if self.caret.path.cell.is_some() {
            return self.cell_below(cx);
        }
        if self.selection_range().is_none() && marklore_core::rules::paragraph_enter_text(&self.doc, &self.caret).is_some() {
            if self.try_enter_display_math(cx) || self.try_enter_code_block(cx) || self.try_enter_details(cx) {
                return;
            }
            if marklore_core::rules::rule_marker(&self.doc, &self.caret).is_some() {
                self.checkpoint_isolated();
                if let Some(rule) = marklore_core::rules::enter_rule(&mut self.doc, &self.caret) {
                    self.caret = rule.caret;
                    return self.edited_span(rule.lo, rule.old_hi, cx);
                }
            }
        }
        self.checkpoint(Kind::Other);
        let before = self.caret.path.clone();
        let block = self.caret.path.block;
        let span = self.take_selection();
        self.caret = marklore_core::rules::enter_before_heading(&mut self.doc, &self.caret)
            .unwrap_or_else(|| self.doc.enter(&self.caret));
        self.cancel_details_motion_if_summary(&before);
        match span {
            Some((lo, hi)) => self.edited_span(lo, hi, cx),
            None => self.edited(block, cx),
        }
    }

    fn shift_enter(&mut self, _: &ShiftEnter, window: &mut Window, cx: &mut Context<Self>) {
        self.modified_enter(true, window, cx);
    }

    fn mod_enter(&mut self, _: &ModEnter, window: &mut Window, cx: &mut Context<Self>) {
        self.modified_enter(false, window, cx);
    }

    fn modified_enter(&mut self, hard_break: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() {
            return;
        }
        if let Some(np) = self.node_selection() {
            if !hard_break {
                return;
            }
            if let Some(p) = np && self.rule_at(p) {
                return self.enter(&Enter, window, cx);
            }
            self.checkpoint_isolated();
            let Some((lo, hi)) = self.take_node_selection(NodeEdit::ReplaceBlock) else { return };
            self.stored_marks = None;
            if let Some(caret) = marklore_core::rules::insert_hard_break(&mut self.doc, &self.caret) {
                self.caret = caret;
            }
            return self.edited_span(lo, hi, cx);
        }
        if self.prop_card.source_open.is_some() {
            return self.exit_frontmatter_source(window, cx);
        }
        if self.raw_block_open.is_some() {
            return self.exit_raw_block(true, window, cx);
        }
        if self.quote_gap.is_some() || self.block_gap.is_some() {
            if hard_break && let Some(block) = self.materialize_quote_gap().or_else(|| self.materialize_block_gap()) {
                self.edited(block, cx);
            }
            return;
        }
        if self.doc.is_math_display(&self.caret.path) {
            return self.exit_math_display(cx);
        }
        if self.doc.is_code(&self.caret.path) {
            return self.exit_code(cx);
        }
        if !hard_break {
            return;
        }
        // Over selected cells, as typing over them (`CellSelection.replace`).
        if self.cells.sel.is_some() {
            self.undo.close();
        }
        self.checkpoint(Kind::Other);
        self.type_over_cells();
        self.stored_marks = None;
        let block = self.caret.path.block;
        let (lo, hi) = self.take_selection().unwrap_or((block, block + 1));
        if let Some(caret) = marklore_core::rules::insert_hard_break(&mut self.doc, &self.caret) {
            self.caret = caret;
            self.edited_span(lo, hi, cx);
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        // In a source opened in place (its own editor in Electron): its text.
        let block = self.caret.path.block;
        if self.prop_card.source_open == Some(block) || self.raw_block_open.as_ref() == Some(&self.caret.path) || self.is_math_open(&self.caret.path) || self.is_diagram_open(&self.caret.path) {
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

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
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
        self.checkpoint(Kind::Other);
        self.copy(&Copy, window, cx);
        self.delete_selection_and_land(cx);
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

    /// Pastes text, read as Markdown (scripts call this too).
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.paste_text_with_mode(text, crate::settings::current().type_markdown, cx);
    }

    pub(crate) fn paste_text_with_mode(&mut self, text: &str, markdown: bool, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() {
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
                && !self.doc.is_local_raw_block(&s.path)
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

    fn handle_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_tab(back, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if !self.editable {
            self.enter_prop_card_from_editor(back, window, cx);
            return;
        }
        if self.node_selection().is_some() {
            return;
        }
        self.stored_marks = None;
        self.leave_cells_for(true);
        if self.caret.path.cell.is_some() {
            return self.next_cell(!back, cx);
        }
        let in_raw_or_code = self.doc.is_code(&self.caret.path)
            || self.doc.is_frontmatter(&self.caret.path)
            || self.doc.is_local_raw_block(&self.caret.path)
            || self.doc.is_math_display(&self.caret.path)
            || self.touches_raw_html_slot();
        if in_raw_or_code || self.list_level(!back, cx) {
            return;
        }
        let in_list = self.caret.path.steps.iter().any(|s| matches!(s, marklore_core::edit::Step::List(..)))
            || self.anchor.as_ref().is_some_and(|a| a.path.steps.iter().any(|s| matches!(s, marklore_core::edit::Step::List(..))));
        if crate::detailsedit::should_tab_enter_prop_card(true, false, in_list, false, true) {
            self.enter_prop_card_from_editor(back, window, cx);
        }
    }

    fn tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_tab(false, window, cx);
    }

    /// Tab, Shift+Tab: every list item the selection touches one level in or out.
    fn list_level(&mut self, sink: bool, cx: &mut Context<Self>) -> bool {
        let a = self.anchor.clone().unwrap_or_else(|| self.caret.clone());
        let snap = self.snapshot();
        let moved = if sink { self.doc.indent_range(&a, &self.caret) } else { self.doc.outdent_range(&a, &self.caret) };
        if let Some((na, nc)) = moved {
            self.push_undo(snap);
            let block = self.caret.path.block;
            self.anchor = self.anchor.is_some().then_some(na);
            self.caret = nc;
            self.edited(block, cx);
            true
        } else {
            false
        }
    }

    fn shift_tab(&mut self, _: &ShiftTab, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_tab(true, window, cx);
    }

    fn step(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_step(forward, select, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if select && self.node_selection().is_some() && self.step_select_atom(forward, cx) {
            return;
        }
        if select
            && self.anchor.is_some()
            && (self.is_selectable_atom(&self.caret.path) || self.sel_edge.head_before || self.sel_edge.head_after)
            && self.step_select_atom(forward, cx)
        {
            return;
        }
        if select && !self.resolve_gap_for_select(forward) {
            return;
        }
        if self.arrow_cells(crate::tablecell::Axis::Horiz, forward, select, cx) {
            return;
        }
        if select && !forward && self.picked_inline
            && let Some(start) = self.formula_selected()
            && self.anchor.as_ref() == Some(&start)
        {
            self.anchor = Some(std::mem::replace(&mut self.caret, start));
        }
        if !select && self.step_from_node_selection(forward, cx) {
            return;
        }
        if select {
            self.quote_gap = None;
            self.block_gap = None;
        } else if self.step_from_quote_gap(forward, cx)
            || self.step_from_block_gap(forward, cx)
            || self.step_from_closed_math(forward, cx)
        {
            return;
        }
        if !select {
            if let Some(range) = self.selection_range() {
                if range.start == range.end && range.task != marklore_core::select::TaskSel::None {
                    self.anchor = None;
                    self.sel_edge.task_anchor = 0;
                    self.sel_edge.task_caret = if forward { 0 } else { 2 };
                    return cx.notify();
                }
                let target = if forward { range.end } else { range.start };
                let keep_tail = forward && range.end_after;
                let keep_head = !forward && range.start_before;
                self.move_to(target, false, cx);
                if keep_tail || keep_head {
                    self.apply_node_landing(self.caret.path.clone(), cx);
                }
                return;
            }
        }
        let f = self.flat();
        let at = self.caret.at;
        if !select && self.step_inline_code_edge(&f, forward, cx) {
            return;
        }
        if self.step_task_edge(forward, select, cx) {
            return;
        }
        // Into a formula beside the caret: in in-place mode, its source opened,
        // the caret at its far end going right, its near end going left
        // (Electron's `stepIn`). In popover mode, arrows step over it as one atom.
        if !select && !crate::settings::current().formula_edit.inline_uses_popover() {
            let beside = if forward { Some(at) } else { (at > 0).then(|| f.prev(at)) };
            if let Some(b) = beside.filter(|&b| matches!(f.atom_at(b), Some(Inline::Math { .. }))) {
                if self.open_formula(self.caret.path.clone(), b, forward, cx) {
                    return;
                }
            }
        }
        let next = if forward { (at < f.text.len()).then(|| f.next(at)) } else { (at > 0).then(|| f.prev(at)) };
        match next {
            Some(n) => self.move_to(Caret { path: self.caret.path.clone(), at: n }, select, cx),
            None => {
                if select && self.step_select_atom(forward, cx) {
                    return;
                }
                if !select && let Some((path, _)) = self.doc.sibling_block(&self.caret.path, forward)
                    && self.is_selectable_atom(&path)
                {
                    return self.apply_node_landing(path, cx);
                }
                if !select && (self.try_leave_quote(forward, cx) || self.try_leave_block(forward, cx) || self.try_leave_details_block(forward, cx)) {
                    return;
                }
                if !select
                    && let Some(path) = self.structural_neighbor(&self.caret.path, forward)
                    && self.is_selectable_atom(&path)
                {
                    return self.apply_node_landing(path, cx);
                }
                if !select && self.caret.path.cell.is_none() && self.doc.sibling_block(&self.caret.path, forward).is_none_or(|(s, _)| s.block != self.caret.path.block) && self.try_enter_index_from_prose(self.caret.path.block, forward, select, cx) { return; }
                if let Some(p) = self.step_place(forward, select) {
                    if !select && self.is_selectable_atom(&p) {
                        return self.apply_node_landing(p, cx);
                    }
                    let at = if forward { 0 } else { self.doc.flat(&p).map(|f| f.text.len()).unwrap_or(0) };
                    self.move_to(Caret { path: p, at }, select, cx);
                }
            }
        }
    }

    fn step_inline_code_edge(&mut self, flat: &Flat, forward: bool, cx: &mut Context<Self>) -> bool {
        use marklore_core::rules::inline_code_sides;

        let at = self.caret.at;
        let (before, after) = inline_code_sides(flat, at);
        let ahead = if forward { after } else { before };
        if before.code != after.code {
            let inside = self.stored_marks.unwrap_or(before).code;
            if ahead.code != inside {
                self.stored_marks = Some(ahead);
                cx.notify();
                return true;
            }
            return false;
        }

        let next = if forward { flat.next(at) } else { flat.prev(at) };
        let (left, right) = inline_code_sides(flat, next);
        if left.code == right.code {
            return false;
        }
        self.move_to(Caret { path: self.caret.path.clone(), at: next }, false, cx);
        self.stored_marks = Some(if forward { left } else { right });
        true
    }

    pub(crate) fn inline_code_ring(&self) -> Option<Range<usize>> {
        let flat = self.flat();
        let at = self.caret.at;
        let (before, after) = marklore_core::rules::inline_code_sides(&flat, at);
        if before.code == after.code || !self.stored_marks.unwrap_or(before).code {
            return None;
        }
        let mut start = if before.code { flat.prev(at) } else { at };
        let mut end = flat.next(start);
        while start > 0 && flat.marks_at(start).code {
            start = flat.prev(start);
        }
        while end < flat.text.len() && flat.marks_at(flat.next(end)).code {
            end = flat.next(end);
        }
        Some(start..end)
    }

    /// Ctrl+Left, Ctrl+Right: by words (`words.rs`); past a block's edge,
    /// into the next block.
    fn word_step(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if select && self.node_selection().is_some() && self.step_select_atom(forward, cx) {
            return;
        }
        if select && !self.resolve_gap_for_select(forward) {
            return;
        }
        if !select
            && (self.block_gap.is_some()
                || (self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path)))
        {
            return self.step(forward, false, cx);
        }
        let text = self.flat().text;
        let at = self.caret.at;
        let to = if forward { crate::words::word_right(&text, at) } else { crate::words::word_left(&text, at) };
        if to == at {
            return self.step(forward, select, cx);
        }
        self.move_to(Caret { path: self.caret.path.clone(), at: to }, select, cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.word_step(false, false, cx))
    }
    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.word_step(true, false, cx))
    }
    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.word_step(false, true, cx)
    }
    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.word_step(true, true, cx)
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.step(false, false, cx))
    }
    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.step(true, false, cx))
    }
    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.step(false, true, cx)
    }
    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.step(true, true, cx)
    }

    fn step_from_node_selection(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(np) = self.node_selection() else {
            return false;
        };
        match np.cloned() {
            None => self.doc_edge(forward, false, cx),
            Some(p) if self.doc.is_math_display(&p) && !self.is_math_open(&p) => {
                if !self.step_from_closed_math(forward, cx) {
                    return false;
                }
            }
            Some(p) => {
                self.node_sel = None;
                self.block_gap = Some((p, forward));
                self.step_from_block_gap(forward, cx);
            }
        }
        true
    }

    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_vertical(down, select, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if select && !self.resolve_gap_for_select(down) {
            return;
        }
        if self.arrow_cells(crate::tablecell::Axis::Vert, down, select, cx) {
            return;
        }
        if !select && self.step_from_node_selection(down, cx) {
            return;
        }
        if select {
            self.quote_gap = None;
            self.block_gap = None;
        } else if self.step_from_quote_gap(down, cx)
            || self.step_from_block_gap(down, cx)
            || self.step_from_closed_math(down, cx)
        {
            return;
        }
        if let Some((_, lay)) = self.active_layout() {
            if let Some((at, upstream)) = lay.vertical(self.caret.at, down, self.upstream) {
                self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
                self.upstream = upstream;
                return;
            }
        }
        if !select && (self.try_leave_quote(down, cx) || self.try_leave_block(down, cx) || self.try_leave_details_block(down, cx) || self.leave_table(down, cx)) {
            return;
        }
        if !select
            && self.caret.path.cell.is_none()
            && let Some(sib) = self.structural_neighbor(&self.caret.path, down)
            && self.is_selectable_atom(&sib)
        {
            return self.apply_node_landing(sib, cx);
        }
        if let Some(c) = self
            .table_vertical(down, select)
            .or_else(|| self.code_vertical(down, select))
            .or_else(|| self.math_vertical(down, select))
            .or_else(|| self.quote_vertical(down, select))
            .or_else(|| self.frontmatter_vertical(down, select))
        {
            if !select && self.is_selectable_atom(&c.path) {
                return self.apply_node_landing(c.path, cx);
            }
            return self.move_to(c, select, cx);
        }
        if !select && self.caret.path.cell.is_none() && self.doc.sibling_block(&self.caret.path, down).is_none_or(|(s, _)| s.block != self.caret.path.block) && self.try_enter_index_from_prose(self.caret.path.block, down, select, cx) { return; }
        match self.neighbour(down) {
            Some(p) => self.move_to(Caret { at: self.column_in(&p, down), path: p }, select, cx),
            // First or last line of the note: to its start or end.
            None => {
                let at = if down { self.flat().text.len() } else { 0 };
                self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
            }
        }
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, false, cx)
    }
    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, false, cx)
    }
    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, true, cx)
    }
    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, true, cx)
    }

    /// Home or End: the start or end of the line as shown (a wrapped
    /// paragraph has several), as in a browser.
    fn line_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_line_edge(end, select, cx) { return; }
        if self.marked.is_some() || (select && !self.resolve_gap_for_select(end)) {
            return;
        }
        if !select && self.block_gap.is_some() {
            self.step_from_block_gap(end, cx);
            return;
        }
        if !select && self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path) {
            return;
        }
        let len = self.flat().text.len();
        let at = self
            .active_layout()
            .map(|(_, l)| l.line_edge(self.caret.at, end, self.upstream))
            .unwrap_or(if end { len } else { 0 });
        self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
        // At a wrap, the end of this line, not the start of the next.
        self.upstream = end;
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, false, cx)
    }
    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, false, cx)
    }
    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, true, cx)
    }
    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, true, cx)
    }

    /// Ctrl+Home, Ctrl+End: the start or end of the note (Electron's
    /// `Mod-Home`, `Mod-End`); with Shift, the selection extended there.
    fn doc_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if select && !self.resolve_gap_for_select(end) {
            return;
        }
        if self.editable && !select {
            let visible = 0..self.doc.blocks.len();
            let edge = if end {
                visible.rev().find(|&block| !self.folded_away(block))
            } else {
                visible.into_iter().find(|&block| !self.folded_away(block))
            };
            if let Some(block) = edge {
                let path = TextPath::top(block);
                let atom = matches!(self.doc.node(&path), Some(Block::Raw { .. } | Block::MathDisplay { .. }))
                    && !self.doc.is_code(&path)
                    && !self.is_math_open(&path)
                    && self.prop_card.source_open != Some(block)
                    && self.raw_block_open.as_ref() != Some(&path);
                if atom {
                    self.move_to(Caret { path: path.clone(), at: 0 }, false, cx);
                    self.close_math_quiet();
                    self.math_edit.closed_sole = self.doc.is_math_display(&path);
                    self.block_gap = Some((path, end));
                    return;
                }
            }
        }
        let can_land = |p: &TextPath| {
            if select {
                self.may_select_to(p)
            } else {
                p.cell.is_none()
                    && !self.doc.is_frontmatter(p)
                    && !self.doc.is_math_display(p)
                    && !self.doc.is_local_raw_block(p)
            }
        };
        let p = if end {
            (0..self.doc.blocks.len())
                .rev()
                .flat_map(|b| self.shown_places_in(b).into_iter().rev())
                .find(&can_land)
        } else {
            (0..self.doc.blocks.len())
                .flat_map(|b| self.shown_places_in(b))
                .find(&can_land)
        };
        let Some(p) = p else { return };
        let at = if end { self.doc.flat(&p).map(|f| f.text.len()).unwrap_or(0) } else { 0 };
        self.move_to(Caret { path: p, at }, select, cx);
    }
    fn doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.doc_edge(false, false, cx)
    }
    fn doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.doc_edge(true, false, cx)
    }
    fn select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) { self.doc_edge(false, true, cx) }
    fn select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) { self.doc_edge(true, true, cx) }

    /// Ctrl+Up, Ctrl+Down (Shift: extending the selection): by paragraphs,
    /// as Windows moves the caret: to the start of the text block, or of the
    /// one before or after it.
    fn para_step(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() || (select && !self.resolve_gap_for_select(down)) {
            return;
        }
        if !select && self.step_from_node_selection(down, cx) {
            return;
        }
        if !select && (self.step_from_quote_gap(down, cx) || self.step_from_block_gap(down, cx)) {
            return;
        }
        if !select && !down && self.caret.at > 0 {
            return self.move_to(Caret { path: self.caret.path.clone(), at: 0 }, false, cx);
        }
        if !select
            && let Some(sib) = self.structural_neighbor(&self.caret.path, down)
            && self.is_selectable_atom(&sib)
        {
            return self.apply_node_landing(sib, cx);
        }
        let path = self.caret.path.clone();
        let to = match self.step_place(down, select) {
            _ if !down && self.caret.at > 0 => Caret { path, at: 0 },
            Some(p) => Caret { path: p, at: 0 },
            None => Caret { at: if down { self.flat().text.len() } else { 0 }, path },
        };
        if !select && self.is_selectable_atom(&to.path) {
            return self.apply_node_landing(to.path, cx);
        }
        self.move_to(to, select, cx);
    }
    fn para_up(&mut self, _: &ParaUp, _: &mut Window, cx: &mut Context<Self>) { self.para_step(false, false, cx) }
    fn para_down(&mut self, _: &ParaDown, _: &mut Window, cx: &mut Context<Self>) { self.para_step(true, false, cx) }
    fn select_para_up(&mut self, _: &SelectParaUp, _: &mut Window, cx: &mut Context<Self>) { self.para_step(false, true, cx) }
    fn select_para_down(&mut self, _: &SelectParaDown, _: &mut Window, cx: &mut Context<Self>) { self.para_step(true, true, cx) }

    fn page_scroll(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_ctx_menu(true, window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.note_manual_scroll(cx);
        let view = f32::from(self.list.viewport_bounds().size.height);
        if view <= 0.0 {
            return;
        }
        let step = view * 0.875;
        self.smooth_scroll.clone().scroll_by(if down { step } else { -step }, window, cx);
        cx.notify();
    }
    fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.page_scroll(false, window, cx);
    }
    fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.page_scroll(true, window, cx);
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_generated_index() { return self.show_toast(marklore_core::i18n::t("自动生成的目录为只读视图"), cx); }
        self.request_save(window, cx);
    }

    pub(crate) fn has_changes(&self) -> bool {
        (self.dirty || self.composition_before.is_some() || self.has_uncommitted_inline_edit())
            && self.baseline.differs(&self.note_text())
    }

    // --- Save baseline, `dirty` and `doc_rev`: their only writers (editor_savebase.rs) ---
    pub(crate) fn saved_text(&self) -> &String { self.baseline.text() }
    pub(crate) fn last_saved_id(&self) -> Option<&marklore_core::treeops::FileIdentity> { self.baseline.saved_id() }
    pub(crate) fn is_dirty(&self) -> bool { self.dirty }
    pub(crate) fn set_dirty(&mut self, dirty: bool) { self.dirty = dirty; }
    pub(crate) fn mark_dirty(&mut self) { self.dirty = true; }
    /// `dirty` from whether `live` (the note as it stands) differs from the baseline.
    pub(crate) fn refresh_dirty(&mut self, live: &str) { self.dirty = self.baseline.differs(live); }
    /// Next `doc_rev`, returning the previous one; undo and redo do not follow (see `bump_rev_keep_redo`).
    pub(crate) fn bump_rev(&mut self) -> u64 { let prev = self.doc_rev; self.doc_rev = prev.wrapping_add(1); prev }
    /// `bump_rev` with the undo shadow following the new revision.
    pub(crate) fn bump_rev_follow_shadow(&mut self) { let prev = self.bump_rev(); self.undo.follow_shadow_rev(prev, self.doc_rev); }
    /// Session draft restore: the draft's `base` becomes the baseline (file id kept), then `dirty` against the note.
    pub(crate) fn restore_draft_base(&mut self, base: String) { self.baseline.rebase_keep_id(base); self.refresh_dirty(&self.note_text()); }
    /// Backlink repair (tree-op queue) rewrote the file under unsaved edits: new baseline, file id cleared.
    pub(crate) fn mark_saved_external(&mut self, text: String) { self.baseline.mark_saved_external(text); self.refresh_dirty(&self.file_text()); }
    /// A confirmed tree rewrite (move, rename, recycle or restore of this note or a folder above it) changed
    /// the file this note saved against: forget its identity so a later save never compares against a stale one.
    pub(crate) fn forget_saved_identity(&mut self) { self.baseline.forget_saved_id(); }
    /// Backlink repair rewrote a file with no unsaved edits: take its text whole, then clear the file id.
    pub(crate) fn reload_external_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if crate::extsync::editor_dirty_for_sync(self, cx) || self.has_changes() {
            return false;
        }
        self.baseline.rebase_keep_id(text.to_string());
        self.replace_whole_document_text(text, cx);
        self.forget_saved_identity();
        true
    }
    /// Replaces the document and its baseline together (generated folder index title); file id kept.
    /// Only a generated folder index: in any other editor it would drop the draft, so it does nothing.
    pub(crate) fn swap_document(&mut self, doc: Document, saved: String) {
        if !self.is_generated_index() { return; }
        self.doc = doc; self.baseline.rebase_keep_id(saved); self.bump_rev();
    }

    pub(crate) fn file_text(&self) -> String {
        self.note_text()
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
            self.index_view = None;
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
        self.drop_overlays_on_doc_replace(cx);
        self.drop_prop_edit();
        let (next_doc, next_diff) = self.open_reader_doc(&text);
        let mut old_doc = std::mem::replace(&mut self.doc, next_doc);
        self.diff_offsets = next_diff;
        self.undo.materialize_raw_text(&mut old_doc);
        self.editable = self.doc.editable();
        self.modes_text_applied(&text, cx);
        if !dirty {
            self.baseline.rebase_keep_id(text);
        }
        self.set_dirty(dirty);
        self.bump_rev();
        self.undo.init_shadow(&self.doc, self.diff_offsets.is_none(), self.doc_rev);
        self.active = None;
        if let Some(ix) = &mut self.index_view {
            ix.on_document_replaced();
        }
        self.places.clear();
        self.places_cache.invalidate();
        self.places_rev = 0;
        self.marked = None;
        self.composition_before = None;
        self.anchor = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.autoscroll_task = None;
        self.reset_pointer_and_hit_state();
        self.clear_raw_block_open();
        self.outline_target = None;
        self.outline_dirty = true;
        self.smooth_scroll.cancel();
        self.caret = resolve_reloaded_caret(&self.doc, &self.caret);
        self.list.reset(self.doc.blocks.len());
        self.scrollbar.cancel(&self.list);
        let font_px = f32::from(self.style.size);
        let block_refs: Vec<&Block> = self.doc.blocks.iter().map(|e| &e.block).collect();
        let (places_cache, places) = crate::sections::PlacesCache::init(
            &self.doc.blocks,
            font_px,
            crate::settings::revision(),
        );
        self.places_cache = places_cache;
        self.places = places;
        self.places_rev = self.doc_rev;
        let col_w = crate::settings::current().column_width_px(font_px);
        let hints = crate::sections::estimate_block_heights(
            &block_refs,
            &self.places,
            font_px,
            self.style.line_height,
            col_w,
            self.editable,
        );
        crate::scrollbar::set_item_height_hints(&self.list, hints);
        self.settle();
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn reload_from_disk(&mut self, cx: &mut Context<Self>) {
        if let Ok(text) = std::fs::read_to_string(&self.file) {
            self.undo.clear();
            self.apply_document_text(text, false, cx);
        }
    }

    pub(crate) fn replace_text_in_memory(&mut self, next: String, cx: &mut Context<Self>) {
        self.apply_document_text(next, true, cx);
    }

    fn reparse_for_cjk_emphasis(&mut self, cx: &mut Context<Self>) {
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
                offset_y: f32::from(top.offset_in_item),
                caret_path: None,
                caret_at: 0,
                target_id,
            };
        }
        if self.is_index_view()
            && let Some((block, offset_y)) = self.pending_index_scroll
        {
            return crate::history::NavAnchor { block, offset_y, caret_path: None, caret_at: 0, target_id };
        }
        let top = self.list.logical_scroll_top();
        let in_index = self.is_index_view();
        crate::history::NavAnchor {
            block: top.item_ix,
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
        self.outline_target = None;
        self.outline_dirty = true;
        self.smooth_scroll.cancel();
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
                    s.list.scroll_to(off);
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
                self.pending_index_scroll = None;
                self.scroll_to_heading_internal(id, false, window, cx);
            } else if self.index_view.as_ref().is_some_and(crate::indexview::index_slots_ready) {
                self.pending_index_scroll = None;
                if let Some(off) = clamp_scroll_offset(anchor.block, anchor.offset_y, self.list.item_count()) {
                    self.list.scroll_to(off);
                    window.refresh();
                    cx.notify();
                }
            } else {
                self.pending_index_scroll = (anchor.block > 0 || anchor.offset_y > 0.0).then_some((anchor.block, anchor.offset_y));
                cx.notify();
            }
            return;
        }
        if let Some(caret) = resolve_nav_caret(&self.doc, anchor) {
            self.caret = caret;
            self.anchor = None;
        }
        if let Some(id) = &anchor.target_id {
            self.scroll_to_heading_internal(id, false, window, cx);
        } else if let Some(off) = clamp_scroll_offset(anchor.block, anchor.offset_y, self.doc.blocks.len()) {
            if expand {
                let target_path = self.nav_anchor_reveal_path(anchor, off.item_ix);
                self.reveal_path_for_navigation(&target_path);
                if !target_path.steps.is_empty() && anchor.offset_y <= 0.5 {
                    self.heading_refine = Some((target_path, 4));
                }
            }
            self.list.scroll_to(off);
            window.refresh();
            cx.notify();
        }
    }

    fn bump_rev_keep_redo(&mut self) {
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
        let cur = self.note_text();
        if cur == *self.saved_text() {
            return;
        }
        let stamped = marklore_core::properties::restamp_note(
            &cur,
            self.saved_text(),
            crate::ctxprops::current_stamp_now(),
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
                        .set_frontmatter_source(&TextPath::top(0), stamped[..front.close_end].to_string());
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
            let new_fm = stamped[..front.close_end].to_string();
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
        self.commit_prop_edit(false, window, cx);
        self.flush_source_before_save(cx);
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
        self.refresh_dirty(&self.note_text());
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
        self.set_dirty(false);
        Ok(())
    }

    // --- UTF-16 offsets for the input method (the caret's block) -------------

    fn to_utf16(text: &str, at: usize) -> usize {
        text[..clamp_char_boundary(text, at)].encode_utf16().count()
    }

    fn from_utf16(text: &str, u: usize) -> usize {
        let mut n = 0;
        for (i, c) in text.char_indices() {
            if n >= u {
                return i;
            }
            n += c.len_utf16();
        }
        text.len()
    }

    fn range_from_utf16(text: &str, r: &Range<usize>) -> Range<usize> {
        Self::from_utf16(text, r.start)..Self::from_utf16(text, r.end)
    }

    pub(crate) fn finish_composition(&mut self, cx: &mut Context<Self>) {
        if let Some(range) = self.marked.clone() {
            let text = self.flat().text[range].to_string();
            self.commit_input(None, &text, cx);
        } else {
            self.composition_before = None;
        }
    }

    /// Commit ordinary input or replace the active preedit with its result.
    fn commit_input(&mut self, range_utf16: Option<Range<usize>>, text: &str, cx: &mut Context<Self>) {
        let cfg = crate::settings::current();
        let composition = self.composition_before.take();
        let composing = composition.is_some();
        if let Some(composition) = composition {
            if text.is_empty() {
                return self.restore(composition.before, cx);
            }
            if !composition.joins_display_edit {
                self.push_undo(composition.before);
            }
            // Later adjacent typing can continue the commit's history group.
            self.undo.join(Kind::Typing, &self.caret, true);
        }
        // Over a block selected whole: it goes, in the same step as what is typed.
        let over_node = if !composing && self.node_selection().is_some() {
            self.checkpoint_isolated();
            let span = self.take_node_selection(NodeEdit::ReplaceInline);
            self.undo.join(Kind::Typing, &self.caret, true);
            span
        } else {
            None
        };
        let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
        if gap_block.is_none() && !composing && over_node.is_none() {
            // Over selected cells: one step with the cells and what is typed.
            if self.cells.sel.is_some() {
                self.undo.close();
            }
            self.checkpoint(Kind::Typing);
        }
        self.type_over_cells();
        let (r, (mut lo, mut hi)) = self.input_range(range_utf16);
        if let Some((nlo, nhi)) = over_node {
            lo = lo.min(nlo);
            hi = hi.max(nhi);
        }
        if let Some(gb) = gap_block {
            lo = lo.min(gb);
            hi = hi.max(gb + 1);
        }
        let pre_input = (!composing
            && cfg.formula_edit.display_uses_popover()
            && !text.is_empty()
            && text.chars().all(char::is_whitespace))
        .then(|| self.snapshot());
        let path = self.caret.path.clone();
        self.doc.delete_range(&path, r.start, r.end);
        let from = Caret { path, at: r.start };
        let stored = self.stored_marks.take();
        let inside_code = stored.unwrap_or_else(|| marklore_core::rules::inline_code_sides(&self.flat(), from.at).0).code;
        let typed_markdown = (cfg.type_markdown && !inside_code)
            .then(|| marklore_core::rules::typed_markdown_source(&self.doc, &from, text)).flatten();
        self.caret = marklore_core::rules::insert_text_with_marks(&mut self.doc, &from, text, stored);
        self.marked = None;
        self.anchor = None;
        let typed_len = self.caret.at.saturating_sub(r.start);
        // A shortcut is part of the input's step (an undo goes back to before it).
        if marklore_core::rules::has_input_rule_match(&self.doc, &self.caret, typed_len) {
            let before_rule = cfg.formula_edit.display_uses_popover().then(|| self.snapshot());
            if let Some(res) = marklore_core::rules::apply_input_rule(&mut self.doc, &self.caret, typed_len) {
                self.caret = res.caret;
                self.edited_span(lo.min(res.lo), hi.max(res.old_hi), cx);
                self.undo.close();
                if let Some(before) = before_rule.filter(|_| self.doc.is_math_display(&self.caret.path)) {
                    self.open_math_display_from_rule(self.caret.path.clone(), (!composing).then_some(before), pre_input, cx);
                }
                return;
            }
        }
        if let Some((source, before)) = typed_markdown
            && let Some(caret) = marklore_core::rules::apply_typed_markdown(&mut self.doc, &self.caret, &source, &before)
        {
            let flat = self.flat();
            self.stored_marks = Some(if caret.at < flat.text.len() { flat.marks_at(flat.next(caret.at)) } else { Default::default() });
            self.caret = caret;
        }
        self.edited_span(lo, hi, cx);
    }

    /// What the input method replaces: its range, else the composition, else
    /// the selection (deleted first: it may span blocks), else nothing at the
    /// caret. Also the top-level blocks the edit may touch.
    fn input_range(&mut self, range_utf16: Option<Range<usize>>) -> (Range<usize>, (usize, usize)) {
        let block = self.caret.path.block;
        if let Some(r) = range_utf16 {
            return (Self::range_from_utf16(&self.flat().text, &r), (block, block + 1));
        }
        if let Some(m) = self.marked.clone() {
            return (m, (block, block + 1));
        }
        let span = self.take_selection().unwrap_or((block, block + 1));
        (self.caret.at..self.caret.at, span)
    }

    // --- Rendering ------------------------------------------------------------

    pub(crate) fn image_context(&self, block_ix: usize) -> crate::images::ImageContext {
        crate::images::ImageContext {
            store: self.images.clone(),
            note_path: self.file.clone(),
            library_root: self.library_root.clone(),
            block_ix,
            viewport_h: self.viewport_h,
            hits: self.image_editing().then(|| self.img_edit.hits.clone()),
            layout: None,
        }
    }

    fn text_block(&self, this: &Entity<Editor>, path: TextPath, style: TextStyle) -> AnyElement {
        let el = TextBlock::new(this.clone(), path.clone(), style)
            .aligned(crate::rawdraw::html::wrap_text_align())
            .into_any_element();
        self.with_inline_pop(&path, el)
    }

    /// A list as `rich.css` lays it out: items indented 1.6 em, 0.35 em
    /// apart; the marker hangs in that indent (disc, circle, square by depth).
    fn render_list(
        &self,
        this: &Entity<Editor>,
        items: &[ListItem],
        start: Option<u64>,
        mark: char,
        base: &TextPath,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let n = f32::from(self.style.size);
        let rs = crate::settings::current().reading_style;
        let nesting = base.steps.iter().filter(|s| matches!(s, Step::List(_, _))).count();
        let child_max_w = (max_width - px(1.6 * n)).max(px(40.0));
        let mut col = div().flex().flex_col();
        for (i, item) in items.iter().enumerate() {
            // As Electron draws them: ink markers, numbers always "N." (CSS
            // `decimal`, whatever the source's `.` or `)`), a task's box in
            // place of the bullet.
            let _ = mark;
            let marker = match (item.task, start) {
                (Some(done), _) => self.task_box(this, base, i, done, window),
                (None, Some(k)) => format!("{}.", k + i as u64).into_any_element(),
                (None, None) => ["•", "◦", "▪"][nesting.min(2)].into_any_element(),
            };
            let mut body = div().flex().flex_col().flex_1().min_w_0();
            let child_wraps = marklore_core::rawview::block_wrapper_aligns(&item.blocks, crate::rawdraw::html::wrap_align());
            for (c, b) in item.blocks.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::List(i, c));
                let gap = if c == 0 { 0.0 } else { crate::sections::list_child_gap(&item.blocks[c - 1], b, rs, n) };
                let el = crate::rawdraw::html::with_wrap_align(child_wraps[c], || {
                    self.render_block_node(this, b, &p, child_max_w, window)
                });
                body = body.child(div().pt(px(gap)).child(el));
            }
            let line = px(n * self.style.line_height);
            col = col.child(
                div()
                    .pt(px(if i == 0 { 0.0 } else { crate::sections::list_item_gap(&items[i - 1], item, rs, n) }))
                    .flex()
                    .flex_row()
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
                            .font(self.style.font.clone())
                            .text_color(self.style.color)
                            .child(marker),
                    )
                    .child(body),
            );
        }
        col.into_any_element()
    }

    pub(crate) fn render_block_node(
        &self,
        this: &Entity<Editor>,
        block: &Block,
        path: &TextPath,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let el = self.render_leaf(this, block, path, max_width, window);
        let visual = self.atom_sel_visual(path);
        let is_text_shell = matches!(block, Block::Paragraph(_) | Block::Heading { .. } | Block::List { .. } | Block::Quote(_) | Block::Details { .. })
            || self.doc.is_html_image_line(path);
        let core = if (is_text_shell && !self.node_covers(path))
            || (matches!(block, Block::Columns(_)) && !self.node_covers(path))
            || self.is_math_open(path) || self.raw_block_open.as_ref() == Some(path) || self.prop_card.source_open == Some(path.block) || self.is_diagram_open(path)
        {
            el
        } else if matches!(block, Block::Columns(_)) {
            div().relative().child(el).children(crate::quoteedit::paint_atom_sel_overlay(visual, crate::theme::palette().accent, self.style.selection)).into_any_element()
        } else {
            let paint_rev = self.doc_rev;
            let mut wrap = div().relative();
            if is_text_shell {
                if self.node_covers(path) { wrap = wrap.bg(self.style.selection); }
                wrap.child(el).into_any_element()
            } else if self.doc.is_code(path) && !self.is_diagram_block(path) {
                if visual != crate::quoteedit::AtomSelVisual::None { wrap = wrap.bg(self.style.selection); }
                wrap.child(el).into_any_element()
            } else {
                if matches!(block, Block::Raw { kind: RawKind::Rule, .. }) {
                    let (editor, path) = (this.clone(), path.clone());
                    wrap = wrap.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                        editor.update(cx, |e, cx| if !e.preview_hit_is_stale(paint_rev) { e.press_atom_block(&path, ev, window, cx); });
                        cx.stop_propagation();
                    });
                }
                if !self.doc.is_math_display(path) && (self.is_selectable_atom(path) || self.doc.table_cells(path).is_some()) {
                    let (hits, hit_path) = (self.math_edit.atom_hits.clone(), path.clone());
                    wrap = wrap.child(crate::mathedit::bounds_recorder(move |b| hits.borrow_mut().push((hit_path.clone(), b))));
                }
                let overlay = if visual == crate::quoteedit::AtomSelVisual::Covered && self.doc.raw_html_has_text_slots(path) {
                    crate::quoteedit::AtomSelVisual::None
                } else {
                    visual
                };
                wrap.child(el).children(crate::quoteedit::paint_atom_sel_overlay(overlay, crate::theme::palette().accent, self.style.selection)).into_any_element()
            }
        };
        let gap_side = self
            .editable
            .then_some(())
            .and(self.block_gap.as_ref())
            .and_then(|(gp, after)| (gp == path).then_some(*after));
        match gap_side {
            Some(after) => div()
                .relative()
                .w_full()
                .child(core)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(self.style.caret)
                        .when(!after, |d| d.top(px(-3.0)))
                        .when(after, |d| d.bottom(px(-3.0))),
                )
                .into_any_element(),
            None => core,
        }
    }

    fn render_leaf(
        &self,
        this: &Entity<Editor>,
        block: &Block,
        path: &TextPath,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let s = &self.style;
        match block {
            Block::Paragraph(_) => self.text_block(this, path.clone(), s.clone()),
            Block::Heading { level, .. } => self.text_block(this, path.clone(), s.heading(*level)),
            Block::List { start, marker, items, .. } => self.render_list(this, items, *start, *marker, path, max_width, window),
            Block::MathDisplay { tex } => self.render_math_display(this, path, tex, window),
            Block::Quote(children) => self.render_quote_block(this, children, path, max_width, window),
            Block::Details { fold, children } => self.render_details_block(this, fold, children, path, max_width, window),
            Block::Columns(cols) => self.render_columns_block(this, cols, path, max_width, window),
            Block::Raw { kind: marklore_core::RawKind::Html, source }
                if marklore_core::imglayout::html_image_line_inlines(source).is_some() =>
            {
                let align = marklore_core::imglayout::html_image_line_inlines(source).and_then(|(_, a)| a);
                crate::textblock::TextBlock::new(this.clone(), path.clone(), s.clone())
                    .with_image_align(align)
                    .into_any_element()
            }
            Block::Raw { kind: marklore_core::RawKind::FrontMatter, source } => {
                self.render_frontmatter_block(this, path, source)
            }
            Block::Raw { kind: marklore_core::RawKind::Other, source }
                if self.raw_block_open.as_ref() == Some(path)
                    || marklore_core::footnotes::is_footnote_def_source(source) =>
            {
                self.render_footnote_def_block(this, path, source)
            }
            Block::Raw { kind: marklore_core::RawKind::Html, source }
                if self.raw_block_open.as_ref() == Some(path) =>
            {
                self.render_open_raw_block(this, path, source)
            }
            Block::Raw { kind: marklore_core::RawKind::IndexRun, .. } => div().into_any_element(),
            Block::Raw { kind, source } => {
                // A Mermaid block drawn as a diagram, or its source with
                // Electron's error line under it (`diagram_view.rs`).
                let diagram_error = match self.render_diagram(this, path, *kind, source, max_width, window) {
                    Ok(drawn) => return drawn,
                    Err(error) => error,
                };
                let mut images = self.image_context(path.block);
                if path.steps.is_empty() && path.cell.is_none() && images.hits.is_some() {
                    images.layout = Some(marklore_core::imglayout::ImagePlace {
                        line: marklore_core::imglayout::ImageLine::top(path.block),
                        index: 0,
                    });
                }
                let raw_marks = self.ai_marks.raw.get(path).map(|spans| crate::rawdraw::RawMarksCtx {
                    spans,
                    editor: this.clone(),
                    list: self.list.clone(),
                    popup: self.ai_marks.popup.clone(),
                    rects: self.ai_marks.raw_rects.clone(),
                    pressed: self.ai_marks.pressed_raw.clone(),
                    has_dialog: self.shell_modal_open || self.modal_dialog.is_some(),
                });
                let el = crate::rawdraw::render_with_marks(
                    max_width,
                    path,
                    *kind,
                    source,
                    s,
                    &self.formulas,
                    Some(&images),
                    self.find_raw_hits(path),
                    raw_marks.as_ref(),
                    Some(&self.table_hits),
                    self.cell_renderer(this, path),
                    self.sorted_order(path).as_deref(),
                    self.code_renderer(this, path).as_deref(),
                    self.html_select_ctx(this, path),
                    window,
                )
                .unwrap_or_else(|| {
                    let hits = self.find_raw_hits(path).and_then(|m| m.get(&0));
                    if hits.is_some() || raw_marks.is_some() {
                        crate::rawdraw::render_fallback_marks(
                            source,
                            s.muted,
                            s,
                            &self.formulas,
                            hits.map(Vec::as_slice),
                            raw_marks.as_ref(),
                        )
                    } else {
                        self.raw(source, s.muted)
                    }
                });
                let drawn = crate::diagram_view::with_error(el, diagram_error, s);
                self.wrap_clickable_raw_html(this, path, drawn)
            }
        }
    }

    fn render_footnotes_section(
        &self,
        this: &Entity<Editor>,
        host_ix: usize,
        max_width: Pixels,
        window: &mut Window,
    ) -> AnyElement {
        let ed_weak = this.downgrade();
        let images = self.image_context(host_ix);
        crate::linkpreview::render_editor_footnotes_section(
            &self.doc,
            max_width,
            &self.style,
            &self.formulas,
            &self.file,
            &ed_weak,
            &images,
            &self.footnotes,
            &self.footnote_bounds,
            window,
        )
    }

    fn raw(&self, source: &str, color: Hsla) -> AnyElement {
        let n = f32::from(self.style.size);
        let mut col = div().flex().flex_col().font(self.style.mono.clone()).text_size(self.style.size * 0.85).text_color(color).bg(self.style.code_bg).px(px(0.5 * n)).py(px(0.25 * n));
        for line in source.lines() {
            col = col.child(div().child(if line.is_empty() { " ".to_string() } else { line.to_string() }));
        }
        col.into_any_element()
    }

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

    pub(crate) fn reveal_ai_mark(&mut self, path: TextPath, at: usize, cx: &mut Context<Self>) {
        self.reveal_path_for_navigation(&path);
        self.scroll_block_to_reveal(path.block);
        self.move_to(Caret { path, at }, false, cx);
    }

    pub(crate) fn reveal_ai_raw_mark(&mut self, path: TextPath, cx: &mut Context<Self>) {
        self.reveal_path_for_navigation(&path);
        self.scroll_block_to_reveal(path.block);
        cx.notify();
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
                offset_y: 0.0,
                caret_path: Some(path.clone()),
                caret_at: 0,
                target_id: None,
            };
            self.emit_event(EditorEvent::HeadingJump { origin, dest }, cx);
        }
        // Electron's `jump` (`select: true`): in Edit mode the caret goes to
        // the heading's start. Set without a reveal, which would cut the glide.
        if self.marked.is_none() && self.doc.flat(path).is_some() {
            self.cells.sel = None;
            self.anchor = None;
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
            window.refresh();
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
            window.refresh();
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
        if self.painted.get(&target.path).is_none() && self.reveal_path_for_navigation(&target.path) {
            cx.notify();
            window.refresh();
            return;
        }
        let painted_y = self.painted.get(&target.path).map(|(b, _)| f32::from(b.origin.y));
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
                window.refresh();
            }
            OutlineStep::Repaint => {
                target.tries -= 1;
                target.repainted_once = true;
                target.last_adjust_top = None;
                self.outline_target = Some(target);
                cx.notify();
                window.refresh();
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
                window.refresh();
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

    pub(crate) fn last_visible_bottom_pad(&self, ix: usize) -> Pixels {
        if !self.is_index_view() && (ix + 1..self.doc.blocks.len()).all(|j| self.folded_away(j)) {
            px((self.viewport_h * 0.25).clamp(80.0, 200.0))
        } else {
            px(0.0)
        }
    }

    pub(crate) fn render_block(&self, this: &Entity<Editor>, ix: usize, window: &mut Window, cx: &App) -> AnyElement {
        #[cfg(feature = "shot")]
        crate::diagram_view::begin_row_render(this.entity_id(), self.doc_rev, ix);
        let Some(e) = self.doc.blocks.get(ix) else { return div().into_any_element() };
        if self.folded_away(ix) {
            return div().into_any_element();
        }
        let is_read_fn_def = self.modes.is_read() && self.footnotes.is_def_block(ix);
        let last_visible = (0..self.doc.blocks.len())
            .rev()
            .find(|&j| !self.folded_away(j) && !self.places.get(j).is_some_and(|p| p.anchor));
        let show_footnotes = self.modes.is_read() && !self.footnotes.is_empty() && last_visible == Some(ix);
        if is_read_fn_def && !show_footnotes {
            return div().into_any_element();
        }
        let place = self.places.get(ix).copied().unwrap_or_default();
        let bottom_pad = self.last_visible_bottom_pad(ix);
        let col_w = px(crate::settings::current().column_width_px(f32::from(self.style.size)));
        let list_w = if self.last_list_w > 1.0 {
            self.last_list_w
        } else {
            f32::from(window.viewport_size().width)
        };
        let pane_w = px(list_w - crate::shell_style::space::S6 * 2.0);
        let eff_col_w = if pane_w > px(120.0) { col_w.min(pane_w) } else { col_w };
        let badge_slot = crate::backlinks::badge_slot(list_w, f32::from(eff_col_w), &self.doc, ix);
        let reserve_right = match badge_slot {
            crate::backlinks::BadgeSlot::ReservedRight { width } => width,
            _ => 0.0,
        };
        let body_w = (eff_col_w - px(place.indent) - px(reserve_right)).max(px(120.0));
        if is_read_fn_def && show_footnotes {
            let fn_el = self.render_footnotes_section(this, ix, eff_col_w, window);
            return div()
                .w_full()
                .when(bottom_pad > px(0.0), |d| d.pb(bottom_pad))
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(fn_el))
                .into_any_element();
        }
        let bc_bar = (ix == 0 && !self.is_index_view()).then(|| self.render_breadcrumb_bar(this, window, cx)).flatten();
        if place.anchor {
            // As `p.anchor-only .raw-inline[data-kind="anchor"]`: 0.75 em,
            // muted at 60 %, 1.4 of its em left of the column (Edit only: the
            // page draws nothing for an empty anchor).
            let fs = 0.75 * f32::from(self.style.size);
            let anchor_row = div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div().w_full().max_w(col_w).h(px(0.0)).relative().child(
                        div()
                            .absolute()
                            .left(px(-1.4 * fs))
                            .top(px(0.0))
                            .px(px(0.3 * fs))
                            .py(px(0.08 * fs))
                            .font(self.style.font.clone())
                            .text_size(px(fs))
                            .line_height(px(1.3 * fs))
                            .text_color(self.style.muted)
                            .opacity(0.6)
                            .when(!self.modes.is_read(), |d| d.child("#")),
                    ),
                );
            if let Some(bc) = bc_bar {
                return div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().w_full().max_w(col_w).child(bc))
                    .child(anchor_row)
                    .into_any_element();
            }
            return anchor_row.into_any_element();
        }
        let first_prompt = (ix == 0).then(|| self.render_first_property_prompt()).flatten();
        let (decor, join) = self.section_decor(this, ix, place, window, cx);
        let badge = self.render_backlink_badge(ix, this);
        let mut body = {
            crate::rawdraw::RULE_JOIN.with(|j| j.set(join));
            let block_el = crate::rawdraw::html::with_wrap_align(place.wrap_align, || {
                self.render_block_node(this, &e.block, &TextPath::top(ix), body_w, window)
            });
            crate::rawdraw::RULE_JOIN.with(|j| j.set(None));
            block_el
        };
        if let Some(folded) = self.section_heading_folded(ix) {
            body = crate::sectionfold::section_heading(ix, body, folded);
        }
        if reserve_right > 0.0 || badge.is_some() {
            let badge_top = crate::backlinks::badge_first_line_top(&e.block, &self.style);
            let margin_left = f32::from((eff_col_w - px(place.indent)).max(px(120.0)));
            let mut wrap = div().w_full().relative();
            if reserve_right > 0.0 {
                wrap = wrap.pr(px(reserve_right));
            }
            wrap = wrap.child(body);
            if let Some(b) = badge {
                let pos = match badge_slot {
                    crate::backlinks::BadgeSlot::RightMargin { gap } => {
                        div().absolute().left(px(margin_left + gap)).top(px(badge_top)).child(b)
                    }
                    crate::backlinks::BadgeSlot::ReservedRight { .. }
                    | crate::backlinks::BadgeSlot::None => {
                        div().absolute().right(px(0.0)).top(px(badge_top)).child(b)
                    }
                };
                wrap = wrap.child(pos);
            }
            body = wrap.into_any_element();
        }
        // The note's column: 680 px by default, centred (Electron's `--note-column`).
        div()
            .w_full()
            .when(bottom_pad > px(0.0), |d| d.pb(bottom_pad))
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(col_w)
                    .child({
                        let ed = this.clone();
                        canvas(
                            move |_, _, cx| ed.update(cx, |e, _| e.begin_block_paint(ix)),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_0()
                    })
                    .when(bc_bar.is_some() || first_prompt.is_some(), |d| d.flex().flex_col())
                    .children(bc_bar)
                    .child(
                        div()
                            .w_full()
                            .relative()
                            .when(first_prompt.is_some(), |d| d.flex().flex_col())
                            .pt(px(place.space_above))
                            .pl(px(place.indent))
                            .children(decor)
                            .children(first_prompt)
                            .child(body)
                            .children(self.section_summary(this, ix)),
                    )
                    .when(show_footnotes, |d| d.child(self.render_footnotes_section(this, ix, eff_col_w, window))),
            )
            .into_any_element()
    }

    fn needs_post_paint_core(&self, window: &Window) -> bool {
        if self.painted_doc_rev != self.doc_rev
            || !self.drag.fresh_blocks.borrow().is_empty()
            || self.img_edit.hits.has_pending()
            || self.has_pending_pin()
            || self.drag.pending_drag_sample.is_some()
            || self.math_pop.is_some()
            || self.last_post_img_state != (self.image_editing(), crate::settings::revision())
        {
            return true;
        }
        let list_w = f32::from(self.list.viewport_bounds().size.width);
        let dpr = window.scale_factor();
        (!self.modes.window_live_resize.get()
            && list_w > 1.0
            && (list_w - self.last_list_w).abs() > 0.5)
            || (dpr > 0.0 && (dpr - self.drag.last_scale_factor).abs() > 0.001)
            || self.drag.row_ys_stale(&self.list, self.doc.blocks.len(), dpr)
    }

    /// Keeps the shell's focus origin current when focus moves between the
    /// note's own panes (rich and source in split view). Focus changes no
    /// longer render the shell, so the origin is captured from focus events.
    fn sync_focus_origin_subs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handles = crate::breadcrumb::note_focus_handles(self, cx);
        if self.focus_origin_subs.as_ref().is_some_and(|(old, _)| *old == handles) {
            return;
        }
        let subs = handles
            .iter()
            .map(|h| {
                cx.on_focus(h, window, |ed, window, cx| {
                    if let Some(shell) = ed.ai_marks.shell.clone() {
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |s, cx| s.capture_focus_origin(window, cx));
                        });
                    }
                })
            })
            .collect();
        self.focus_origin_subs = Some((handles, subs));
    }
}

impl gpui::EventEmitter<EditorEvent> for Editor {}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _editor_lease = enter_editor_lease();
        if self.editable {
            self.reveal_caret_fold();
        }
        if self.ctx_menu.as_ref().is_some_and(|m| !m.focus.is_focused(window)) {
            self.ctx_menu = None;
        }
        self.dialog_focus.sync(self.modal_dialog.is_some(), &self.focus, window, cx);
        self.sync_math_pop_focus(window, cx);
        self.reconcile_breadcrumb_focus(window, cx);
        self.sync_focus_origin_subs(window, cx);
        if !self.doc.blocks.is_empty() {
            self.smooth_scroll.warm_ahead_if_idle(window);
        }
        let t_render = crate::trace::begin();
        self.snapshot_images();
        self.modes.end_preview_press();
        #[cfg(feature = "shot")]
        crate::diagram_view::prune_invisible_paint_state(cx.entity_id(), self.doc_rev);
        let touch = self.outline_touch.take();
        if self.footnotes_rev != self.doc_rev {
            let shifted = self.footnotes_rev.wrapping_add(1) == self.doc_rev
                && touch.is_some_and(|t| {
                    t.rev == self.doc_rev
                        && std::sync::Arc::make_mut(&mut self.footnotes)
                            .shift_after_edit(&self.doc, t.lo, t.old_hi, t.new_hi)
                });
            if !shifted {
                self.footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&self.doc));
            }
            self.footnotes_rev = self.doc_rev;
        }
        self.sync_backlinks_if_needed(cx);
        self.sync_prop_card_leading_h1();
        let cur_anchor_mode = crate::settings::current().outline_anchors;
        if self.outline_anchors_mode != cur_anchor_mode {
            self.outline_anchors_mode = cur_anchor_mode;
            self.outline_dirty = true;
        }
        let after_anchor = cur_anchor_mode != crate::settings::OutlineAnchorsMode::Off
            && touch.is_some_and(|t| {
                t.lo > 0 && self.places.get(t.lo - 1).is_some_and(|p| p.anchor)
            });
        let count_changed = touch.is_some_and(|t| t.old_hi != t.new_hi);
        let in_index_view = self.is_index_view();
        if !in_index_view
            && self.index_view.as_mut().is_some_and(|ix| {
                std::mem::replace(&mut ix.outline_slots_rev, u64::MAX) != u64::MAX
            })
        {
            self.outline_dirty = true;
        }
        let outline_stale = !in_index_view
            && (self.outline_dirty
                || (self.outline_rev != self.doc_rev
                    && (after_anchor
                        || !crate::outline::splice_if_spared(
                            &self.doc,
                            &mut self.outline_flags,
                            &mut self.outline_items,
                            touch,
                            self.doc_rev,
                        ))));
        if !in_index_view {
            self.outline_rev = self.doc_rev;
            self.outline_dirty = false;
        }
        if outline_stale {
            let t_ol = crate::trace::begin();
            let block_counts: std::collections::HashMap<usize, usize> = self
                .backlinks
                .targets
                .iter()
                .map(|t| (t.block_ix, t.own_count))
                .collect();
            self.outline_items = Rc::new(marklore_core::outline::extract_outline_with_anchors(
                &self.doc,
                cur_anchor_mode.to_core(),
                &block_counts,
            ));
            self.outline_flags = crate::outline::outline_flags(&self.doc);
            crate::trace::end(t_ol, "outline", "extract");
            self.refresh_breadcrumb_title();
            self.last_spy_sent = None;
            self.emit_event(EditorEvent::OutlineItems(self.outline_items.clone()), cx);
        } else if !in_index_view && count_changed {
            self.last_spy_sent = None;
            self.emit_event(EditorEvent::OutlineItems(self.outline_items.clone()), cx);
        }
        if self.prepare_folds(window, cx) {
            window.refresh();
        }
        if let Some(src) = self.modes.source.as_ref().filter(|_| self.modes.is_source())
            && let Some(list) = self.modes.source_list.as_ref()
        {
            let id = src.entity_id();
            if self.source_list.as_ref().is_none_or(|(prev, _)| *prev != id) {
                self.source_list = Some((id, list.clone()));
            }
        } else {
            self.source_list = None;
        }
        if let Some(el) = self.render_source(window, cx) {
            crate::trace::end(t_render, "render", "");
            return el;
        }
        if self.prop_card.editing.is_some() {
            if self.prop_input_focused(window, cx) {
                self.prop_card.edit_saw_focus = true;
            } else if self.prop_card.edit_saw_focus {
                let commit_ed = cx.entity();
                window.defer(cx, move |window, cx| {
                    commit_ed.update(cx, |e, cx| e.commit_prop_edit_only(false, window, cx));
                });
            }
        }
        self.viewport_h = f32::from(self.list.viewport_bounds().size.height);
        let preview_w = self.chrome_insets.get().preview_w;
        if preview_w > 1.0 && (preview_w - self.last_list_w).abs() > 0.5 {
            self.last_list_w = preview_w;
            if !self.modes.window_live_resize.get() {
                self.list.remeasure();
            }
        }
        self.sync_viewport_style(window.scale_factor(), f32::from(window.viewport_size().width));
        let inset = px(self.toolbar_note_top(window).max(Self::breadcrumb_bar_height()));
        crate::smooth_scroll::set_first_item_inset(&self.list, &mut self.note_top_inset, inset);
        self.sync_cached_hit_positions();
        self.begin_hit_frame(self.last_list_w);
        self.snapshot_bubble_anchor();
        // Recompute section places only when document content or zoom size changes.
        let font_px = f32::from(self.style.size);
        let settings_rev = crate::settings::revision();
        if self.places_rev != self.doc_rev
            || !self.places_cache.matches(font_px, settings_rev, self.doc.blocks.len())
        {
            let t_places = crate::trace::begin();
            let changed = self.places_cache.sync(
                &self.doc.blocks,
                font_px,
                settings_rev,
                touch,
                self.places_rev,
                self.doc_rev,
                &mut self.places,
            );
            for i in changed {
                self.remeasure_doc_block(i);
            }
            self.places_rev = self.doc_rev;
            crate::trace::end(t_places, "places", "");
        }
        if self.prepare_index_view_render(window, cx)
            && let Some((b, y)) = self.pending_index_scroll.take()
            && let Some(off) = clamp_scroll_offset(b, y, self.list.item_count())
        {
            self.list.scroll_to(off);
            window.refresh();
        }
        let this = cx.entity();
        crate::motion::register_note_hover_owner(this.entity_id(), self.list.clone());
        let name = self.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let zoom_badge = if self.zoom_pct != 100 { format!("{}% · ", self.zoom_pct) } else { String::new() };
        let header = format!(
            "{}{} · {}{} · {} · Ctrl+S saves",
            if self.dirty { "● " } else { "" },
            name,
            zoom_badge,
            self.status,
            self.backend
        );
        let show_debug = debug_bar_enabled();
        let banner = if show_debug {
            Some((self.style.muted, header))
        } else if (!self.editable && self.modes.mode == crate::modes::Mode::Edit) || self.modes.save_failed {
            let color = if self.modes.save_failed {
                crate::theme::palette().danger
            } else {
                self.style.muted
            };
            Some((color, self.status.clone()))
        } else {
            None
        };
        let items = this.clone();
        let key_ctx = if self.is_index_view() && self.index_row_focused() {
            "Editor IndexView"
        } else {
            "Editor"
        };
        let out = div()
            .key_context(key_ctx)
            .track_focus(&self.focus)
            .map(|d| crate::modes::editor_actions(d, cx))
            .map(|d| Self::bind_index_extra_actions(d, cx))
            .on_action(cx.listener(|e, _: &crate::ctxmenu::OpenContextMenu, w, cx| {
                if !e.index_row_focused() && !e.has_l3_modal() && e.focus.is_focused(w) {
                    e.open_ctx_menu_at_caret(w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::shift_enter))
            .on_action(cx.listener(Self::mod_enter))
            .on_action(cx.listener(Self::tab))
            .on_action(cx.listener(Self::shift_tab))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .on_action(cx.listener(Self::para_up))
            .on_action(cx.listener(Self::para_down))
            .on_action(cx.listener(Self::select_para_up))
            .on_action(cx.listener(Self::select_para_down))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(|e, _: &OpenFind, window, cx| e.open_find(window, cx)))
            .on_action(cx.listener(|e, _: &FindNext, window, cx| {
                if e.find.is_some() {
                    e.step_find(true, window, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &FindPrev, window, cx| {
                if e.find.is_some() {
                    e.step_find(false, window, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &CloseFind, window, cx| {
                if e.cancel_image_gesture(cx) {
                    return;
                }
                if e.breadcrumb.has_open_menu() {
                    e.close_breadcrumb_menu(cx);
                } else if e.is_preview_visible(cx) && !e.is_preview_pinned(cx) {
                    e.dismiss_link_preview(true, cx);
                } else if e.backlinks.card.is_some() {
                    e.close_backlinks_card(cx);
                } else if e.try_index_escape(window, cx) {
                } else if e.find.is_some() {
                    e.close_find(window, cx);
                } else if e.prop_card.source_open.is_some() {
                    e.exit_frontmatter_source(window, cx);
                } else if e.raw_block_open.is_some() {
                    e.exit_raw_block(false, window, cx);
                } else if e.close_diagram_escape(window, cx) {
                } else if e.math_pop.is_some() {
                    e.finish_math_pop(false, cx);
                    window.focus(&e.focus, cx);
                } else if e.math_edit.open.is_some() {
                    e.close_math_escape(window, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &EditLink, window, cx| {
                if e.toolbar_source().is_some() {
                    e.open_source_link_form(window, cx);
                } else {
                    e.open_link_box(window, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &ToggleBold, _, cx| {
                e.toggle_format(marklore_core::rules::FormatMark::Strong, cx);
            }))
            .on_action(cx.listener(|e, _: &ToggleItalic, _, cx| {
                e.toggle_format(marklore_core::rules::FormatMark::Em, cx);
            }))
            .map(|el| toolbar::bind_editor_actions(el, cx))
            .on_action(cx.listener(|e, _: &crate::bubble::FocusBubble, window, cx| {
                e.focus_bubble(window, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|e, ev: &gpui::MouseUpEvent, window, cx| {
                if !e.handle_index_drag_up(ev.position, cx) { e.release_at(ev, window, cx); }
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|e, ev: &gpui::MouseUpEvent, window, cx| {
                if !e.handle_index_drag_up(ev.position, cx) { e.release_at(ev, window, cx); }
            }))
            // A drag past the window's edge: the window holds the mouse, but
            // no element is under the pointer there, so this listens to every
            // move rather than to moves over the editor. A shell dialog owns
            // the whole window, including these capture-phase handlers.
            .when(!self.shell_modal_open, |d| d.child({
                let mover = this.clone();
                let zoomer = this.clone();
                let ctx_mouse = this.clone();
                canvas(
                    |area, window, _| window.insert_hitbox(area, gpui::HitboxBehavior::Normal),
                    move |_, editor_hit, window, _| {
                        let ctx_mouse = ctx_mouse.clone();
                        let hit = editor_hit.clone();
                        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                if ctx_mouse.read(cx).modes.has_active_preview_press() {
                                    ctx_mouse.update(cx, |e, _| e.modes.end_preview_press());
                                }
                                return;
                            }
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            if ctx_mouse.read(cx).link_hover.is_pointer_active() {
                                ctx_mouse.update(cx, |e, cx| e.dismiss_link_tooltip(true, cx));
                            }
                            let (ctx_hit, bar_bounds, link_bounds, picker_nav_bounds, bl_card_bounds, preview_card_bounds, bubble_bounds, picker_bounds, prop_bounds, bc_menu_bounds, math_pop_bounds, math_pop_formula_hit, view_bounds, has_menu, has_link_box, has_bl_card, has_preview, has_color_picker, has_prop_edit, has_bc_menu, bc_anchor_hit, has_math_pop, has_dialog) = {
                                let e = ctx_mouse.read(cx);
                                (
                                    e.ctx_menu_contains(ev.position),
                                    e.find_bar_bounds(),
                                    e.link_box_bounds(),
                                    e.link_picker_bounds(),
                                    e.backlinks.card_bounds(),
                                    e.preview_contains(ev.position, cx),
                                    e.bubble_bounds(),
                                    e.color_picker_bounds(),
                                    e.prop_edit_bounds(),
                                    e.breadcrumb.menu_bounds.get(),
                                    e.math_pop_bounds(),
                                    e.math_pop_formula_contains(ev.position),
                                    e.list.viewport_bounds(),
                                    e.ctx_menu.is_some(),
                                    e.link_box.is_some(),
                                    e.backlinks.card.is_some(),
                                    e.is_preview_visible(cx),
                                    e.color_picker.open.is_some(),
                                    e.prop_card.editing.is_some(),
                                    e.breadcrumb.has_open_menu(),
                                    e.breadcrumb_anchor_contains(ev.position),
                                    e.math_pop.is_some(),
                                    e.modal_dialog.is_some() || e.backlinks.repair_dialog.is_some() || e.diagram_viewer.is_some(),
                                )
                            };
                            if has_dialog {
                                return;
                            }
                            let in_view = view_bounds.contains(&ev.position) && hit.is_hovered(window);
                            let (in_preview, need_press_update) = {
                                let e = ctx_mouse.read(cx);
                                let in_preview = in_view
                                    && !e.preview_overlay_contains(ev.position, cx)
                                    && matches!(ev.button, MouseButton::Left | MouseButton::Right);
                                (in_preview, in_preview || e.modes.has_preview_press_state())
                            };
                            let fresh_press = if need_press_update {
                                ctx_mouse.update(cx, |e, _| {
                                    if in_preview {
                                        e.modes
                                            .begin_preview_press(
                                                e.painted_doc_rev,
                                                e.doc_rev,
                                                ev.button,
                                                ev.click_count,
                                                true,
                                            )
                                            .is_some()
                                    } else {
                                        e.modes.clear_non_preview_press(ev.button, ev.click_count);
                                        false
                                    }
                                })
                            } else {
                                false
                            };
                            if fresh_press {
                                let end_mouse = ctx_mouse.clone();
                                cx.defer(move |cx| {
                                    if end_mouse.read(cx).modes.has_active_preview_press() {
                                        end_mouse.update(cx, |e, _| e.modes.end_preview_press());
                                    }
                                });
                            }
                            if has_math_pop
                                && !math_pop_bounds.is_some_and(|b| b.contains(&ev.position))
                                && !math_pop_formula_hit
                            {
                                ctx_mouse.update(cx, |e, cx| {
                                    e.finish_math_pop(true, cx);
                                });
                            }
                            if has_bc_menu
                                && !bc_menu_bounds.is_some_and(|b| b.contains(&ev.position))
                                && !bc_anchor_hit
                            {
                                ctx_mouse.update(cx, |e, cx| e.close_breadcrumb_menu(cx));
                            }
                            if ev.button == MouseButton::Left && in_preview {
                                ctx_mouse.update(cx, |e, cx| {
                                    if !e.preview_paint_is_stale() {
                                        e.note_manual_scroll(cx);
                                    }
                                });
                            }
                            let in_card = bl_card_bounds.is_some_and(|b| b.contains(&ev.position))
                                || preview_card_bounds;
                            if has_bl_card && !in_card && !ctx_mouse.read(cx).backlinks.badge_hits.borrow().values().any(|b| b.contains(&ev.position)) {
                                ctx_mouse.update(cx, |e, cx| e.close_backlinks_card(cx));
                            }
                            if has_preview && !in_card {
                                if let Some(pk) = ctx_mouse.read(cx).note_peek().cloned()
                                    && pk.read(cx).has_ctx_menu()
                                {
                                    pk.update(cx, |p, cx| p.close_ctx_menu(cx));
                                }
                                if in_view {
                                    ctx_mouse.update(cx, |e, cx| e.dismiss_link_preview(false, cx));
                                }
                            }
                            if has_prop_edit && !prop_bounds.is_some_and(|b| b.contains(&ev.position)) {
                                ctx_mouse.update(cx, |e, cx| e.commit_prop_edit_only(false, window, cx));
                            }
                            if has_link_box
                                && !link_bounds.is_some_and(|b| b.contains(&ev.position))
                                && !picker_nav_bounds.is_some_and(|b| b.contains(&ev.position))
                            {
                                let restore = ev.button != MouseButton::Right && in_view;
                                ctx_mouse.update(cx, |e, cx| e.close_link_box(restore, window, cx));
                            }
                            if has_color_picker
                                && !picker_bounds.is_some_and(|b| b.contains(&ev.position))
                                && !bubble_bounds.is_some_and(|b| b.contains(&ev.position))
                            {
                                let restore = ev.button != MouseButton::Right && in_view;
                                ctx_mouse.update(cx, |e, cx| e.close_color_picker(restore, window, cx));
                            }
                            if ev.button == MouseButton::Right {
                                if ctx_hit
                                    || (has_link_box && link_bounds.is_some_and(|b| b.contains(&ev.position)))
                                    || bubble_bounds.is_some_and(|b| b.contains(&ev.position))
                                    || (has_color_picker && picker_bounds.is_some_and(|b| b.contains(&ev.position)))
                                {
                                    // Let overlay buttons handle right-click without opening ctx_menu.
                                    if !(bubble_bounds.is_some_and(|b| b.contains(&ev.position))) {
                                        cx.stop_propagation();
                                    }
                                } else if in_view
                                    && !in_card
                                    && !bar_bounds.is_some_and(|b| b.contains(&ev.position))
                                {
                                    cx.stop_propagation();
                                    ctx_mouse.update(cx, |e, cx| {
                                        if !e.try_open_index_ctx_menu(ev.position, window, cx) {
                                            e.open_ctx_menu(ev.position, window, cx);
                                        }
                                    });
                                } else if has_menu {
                                    ctx_mouse.update(cx, |e, cx| e.close_ctx_menu(false, window, cx));
                                }
                            } else if has_menu && !ctx_hit {
                                ctx_mouse.update(cx, |e, cx| e.close_ctx_menu(in_view, window, cx));
                            }
                        });
                        let mods = mover.clone();
                        let mover = mover.clone();
                        let hit = editor_hit.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                if mover.read(cx).index_view.as_ref().is_some_and(|ix| ix.drag.is_some()) {
                                    mover.update(cx, |e, cx| {
                                        e.handle_index_drag_move(ev.position, ev.pressed_button == Some(MouseButton::Left), cx);
                                    });
                                }
                            } else if phase == DispatchPhase::Bubble {
                                crate::links::dispatch_editor_pointer_move(&mover, ev, hit.is_hovered(window), window, cx);
                            }
                        });
                        window.on_modifiers_changed(move |ev, _, cx| {
                            mods.update(cx, |e, cx| e.on_link_modifiers_changed(ev, cx));
                        });
                        let zoomer = zoomer.clone();
                        window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                            if !crate::smooth_scroll::is_capture(phase) {
                                return;
                            }
                            // The diagram viewer takes the wheel itself (zoom).
                            if zoomer.read(cx).diagram_viewer.is_some() {
                                return;
                            }
                            if zoomer.read(cx).modal_dialog.is_some() || zoomer.read(cx).backlinks.repair_dialog.is_some() {
                                cx.stop_propagation();
                                return;
                            }
                            if zoomer.read(cx).preview_contains(ev.position, cx)
                                || zoomer.read(cx).backlinks.card_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).link_picker_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).math_pop_bounds().is_some_and(|b| b.contains(&ev.position))
                                || zoomer.read(cx).breadcrumb.menu_bounds.get().is_some_and(|b| b.contains(&ev.position))
                                || crate::diagram_view::diagram_takes_scroll(zoomer.entity_id(), ev.position, crate::keys::primary_or_ctrl(&ev.modifiers))
                            {
                                return;
                            }
                            if {
                                let e = zoomer.read(cx);
                                e.link_hover.is_pointer_active()
                                    || e.is_preview_visible(cx)
                                    || e.backlinks.card.as_ref().is_some_and(|c| !c.pinned)
                            } {
                                zoomer.update(cx, |e, cx| {
                                    e.dismiss_link_tooltip(false, cx);
                                    e.dismiss_link_preview(false, cx);
                                    if e.backlinks.card.as_ref().is_some_and(|c| !c.pinned) {
                                        e.close_backlinks_card(cx);
                                    }
                                });
                            }
                            if zoomer.read(cx).ctx_menu.is_some() {
                                zoomer.update(cx, |e, cx| e.close_ctx_menu(true, window, cx));
                            }
                            if zoomer.read(cx).breadcrumb.has_open_menu() {
                                zoomer.update(cx, |e, cx| e.close_breadcrumb_menu(cx));
                            }
                            if zoomer.read(cx).link_box.is_some() {
                                zoomer.update(cx, |e, cx| e.close_link_box(true, window, cx));
                            }
                            if zoomer.read(cx).color_picker.open.is_some() {
                                zoomer.update(cx, |e, cx| e.close_color_picker(true, window, cx));
                            }
                            if zoomer.read(cx).bubble.is_shown() {
                                zoomer.update(cx, |e, cx| {
                                    if e.bubble.focus.is_focused(window) {
                                        window.focus(&e.focus, cx);
                                    }
                                    e.bubble.clear_shown();
                                    cx.notify();
                                });
                            }
                            // The narrow library overlays this editor. Its wheel must reach the tree.
                            if !editor_hit.should_handle_scroll(window) { return; }
                            if crate::keys::primary_or_ctrl(&ev.modifiers) {
                                cx.stop_propagation();
                                if let Some(step) = crate::smooth_scroll::ctrl_wheel_zoom(ev.delta) {
                                    zoomer.update(cx, |e, cx| e.zoom_by(step, window, cx));
                                }
                            } else {
                                let over = zoomer.read(cx).list.viewport_bounds().contains(&ev.position);
                                if !over {
                                    return;
                                }
                                // Wheel notches glide on the spring; touchpad
                                // input is smoothed to an even pace per frame
                                // (Electron's setting 触控板、滚轮与滚动条).
                                if let Some((delta, motion)) = crate::smooth_scroll::wheel_dy(ev.delta) {
                                    cx.stop_propagation();
                                    let smooth = zoomer.read(cx).smooth_scroll.clone();
                                    zoomer.update(cx, |e, cx| e.note_manual_scroll(cx));
                                    smooth.scroll_wheel(delta, motion, window, cx);
                                }
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(crate::theme::palette().reading_paper)
            .text_color(self.style.color)
            .font(crate::shell_style::ui_font(cx))
            .text_size(self.style.size)
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("editor-root"))
                }
                #[cfg(not(feature = "shot"))]
                d
            })
            .when_some(banner, |d, (color, text)| {
                let sm = crate::shell_style::typography::CHROME_SM;
                d.child(
                    div()
                        .px(px(crate::shell_style::space::S6))
                        .py(px(crate::shell_style::space::S2))
                        .font(crate::shell_style::ui_font(cx))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(color)
                        .child(text),
                )
            })
            .child(
                div()
                    .id("editor-drop-zone")
                    .relative()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::click_editor_blank))
                    .on_drag_move::<gpui::ExternalPaths>(cx.listener(|e, ev, _, cx| {
                        e.on_file_drag_move(ev, cx);
                    }))
                    .on_file_drop_exit(cx.listener(|e, _, _, cx| {
                        e.on_file_drag_exit(cx);
                    }))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child({
                                let (list_h, pre) = (self.list_layout_h.clone(), this.clone());
                                canvas(
                                    move |bounds, window, cx| {
                                        list_h.set(f32::from(bounds.size.height));
                                        let ed = pre.read(cx);
                                        ed.note_list_layout_bounds(bounds);
                                        ed.begin_media_paint_frame(window, cx);
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full()
                            })
                            .child(
                                list(self.list.clone(), move |ix, window, cx| {
                                    let t_rb = crate::trace::begin();
                                    let el = items.read(cx).render_list_item(&items, ix, window, cx);
                                    crate::trace::end(t_rb, "render_blocks", "");
                                    el
                                })
                                .size_full()
                                // Keep text inset inside the list clip in both Read and Edit so
                                // margin fold/section controls can paint and receive input.
                                .px(px(crate::shell_style::space::S6)),
                            )
                            .children(self.render_location_highlight(&this))
                            .child(crate::textblock::linkhover::overlay(self, &this))
                            .children(self.render_section_rails(&this))
                            // Electron's #reader scrollbar sits on the pane's own edge.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right(px(0.0))
                                    .w(px(crate::shell_style::space::S6))
                                    .child(self.scrollbar.render(
                                        self.list.clone(),
                                        self.style.color,
                                        self.smooth_scroll.clone(),
                                    )),
                            ),
                    )
                    .children(self.render_find_bar(window, cx))
                    .children(self.render_image_overlay(&this, cx))
                    .children(self.render_editing_toolbar(window, cx))
                    .when(!self.has_l3_modal(), |d| {
                        d.children(self.render_bubble(window, cx))
                            .children(self.render_color_picker(window, cx))
                            .children(self.render_link_box(window, cx))
                            .children(self.render_link_picker(window, cx))
                            .children(self.render_ctx_menu(window, cx))
                            .children(self.render_index_overlays(&this, window, cx))
                            .children(self.render_breadcrumb_menu(&this, window, cx))
                            .children(self.render_link_tooltip(window, cx))
                            .children(self.render_backlinks_card(window, cx))
                    })
                    .children(self.render_toast(cx)),
            )
            .children(self.modal_dialog.as_ref().map(|d| d.render(&self.dialog_focus)))
            .children(self.render_repair_dialog(window, cx))
            .children(self.render_diagram_viewer(window, cx))
            .children(self.render_toolbar_form(window, cx))
            // Runs after `list` paints: only request another animation frame when
            // the active block was not painted (still off-screen).
            .child({
                let post = this.clone();
                canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        // The text input handler (IME, typing) is registered here,
                        // outside the list: content holding one is kept off
                        // gpui-fast's scroll layer, and every scroll frame would
                        // then render and paint all rows again.
                        let (focus, editable, area) = {
                            let e = post.read(cx);
                            #[cfg(feature = "shot")]
                            crate::diagram_view::sync_paint_state(post.entity_id(), e.doc_rev, &e.list);
                            (e.focus.clone(), e.editable && !e.index_row_focused(), e.list.viewport_bounds())
                        };
                        if editable && focus.is_focused(window) {
                            window.handle_input(&focus, gpui::ElementInputHandler::new(area, post.clone()), cx);
                        }
                        {
                            let (images, doc_rev, list) = {
                                let e = post.read(cx);
                                (e.images.clone(), e.doc_rev, e.list.clone())
                            };
                            crate::images::finish_media_paint_frame_from(
                                &images,
                                doc_rev,
                                &list,
                                post.entity_id(),
                                cx,
                            );
                        }
                        if post.read(cx).needs_post_paint_core(window) {
                            post.update(cx, |e, ecx| {
                                e.painted_doc_rev = e.doc_rev;
                                let list_w = f32::from(e.list.viewport_bounds().size.width);
                                let width_remeasured = !e.modes.window_live_resize.get()
                                    && list_w > 1.0
                                    && (list_w - e.last_list_w).abs() > 0.5;
                                if width_remeasured {
                                    e.last_list_w = list_w;
                                    e.list.remeasure();
                                    ecx.notify();
                                }
                                e.sync_hit_geometry(window.scale_factor(), true);
                                e.sync_math_pop_anchor(window, ecx);
                                e.snapshot_images();
                                e.last_post_img_state = (e.image_editing(), crate::settings::revision());
                                #[cfg(all(test, feature = "shot"))]
                                crate::modes::note_painted_frame(post.entity_id(), e);
                                e.flush_post_paint_drag_and_pin(width_remeasured, window, ecx);
                            });
                        } else {
                            #[cfg(all(test, feature = "shot"))]
                            crate::modes::note_painted_frame(post.entity_id(), post.read(cx));
                        }
                        if post.read(cx).needs_post_paint(window) {
                            post.update(cx, |e, ecx| {
                                e.sync_bubble_after_paint(window, ecx);
                                e.step_pending_heading(window, ecx);
                                e.step_outline_target(window, ecx);
                                e.step_outline_spy(ecx);
                                e.step_find_reveal(window);
                                if e.zoom_pin.is_some() {
                                    e.scroll_block_to_reveal(e.caret.path.block);
                                    e.zoom_pin_tries += 1;
                                    if e.zoom_pin_tries < 6 {
                                        window.request_animation_frame();
                                    } else {
                                        e.zoom_pin = None;
                                    }
                                } else if e.reveal > 0 {
                                    if e.dragging {
                                        e.reveal = 0;
                                    } else {
                                        match e.reveal {
                                        // The caret's block lies just past the
                                        // edge: glide it in; the glide's end asks
                                        // for the exact caret line.
                                        2 if !ecx.reduce_motion() && e.near_reveal_shift().is_some() => {
                                            let shift = e.near_reveal_shift().unwrap_or_default();
                                            e.reveal = 0;
                                            let smooth = e.smooth_scroll.clone();
                                            smooth.scroll_by_caret(f32::from(shift), window, ecx);
                                        }
                                        2 => {
                                            e.reveal = 1;
                                            e.scroll_block_to_reveal(e.caret.path.block);
                                            crate::trace::count_reveal_anim();
                                            window.request_animation_frame();
                                        }
                                        1 => {
                                            e.scroll_block_to_reveal(e.caret.path.block);
                                            e.reveal_tries += 1;
                                            if e.reveal_tries < 6 {
                                                crate::trace::count_reveal_anim();
                                                window.request_animation_frame();
                                            } else {
                                                e.reveal = 0;
                                            }
                                        }
                                            _ => {}
                                        }
                                    }
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_0()
            });
        crate::trace::end(t_render, "render", "");
        out.into_any_element()
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(&mut self, range_utf16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let f = self.flat();
        let r = Self::range_from_utf16(&f.text, &range_utf16);
        actual.replace(Self::to_utf16(&f.text, r.start)..Self::to_utf16(&f.text, r.end));
        Some(f.text[r].to_string())
    }

    fn selected_text_range(&mut self, _ignore: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let f = self.flat();
        // A selection over several blocks shows the input method the caret.
        let r = self.sel_in_block().unwrap_or(self.caret.at..self.caret.at);
        Some(UTF16Selection {
            range: Self::to_utf16(&f.text, r.start)..Self::to_utf16(&f.text, r.end),
            reversed: self.anchor.as_ref().is_some_and(|a| (&a.path, a.at) > (&self.caret.path, self.caret.at)),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let f = self.flat();
        self.marked.as_ref().map(|m| Self::to_utf16(&f.text, m.start)..Self::to_utf16(&f.text, m.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(cx);
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_drag_move(cx);
        if self.editable && !(self.library_root.is_some() && !self.focus.is_focused(window)) {
            self.commit_pending_source(cx);
        }
        if !self.editable
            || self.modal_dialog.is_some()
            || self.link_box.is_some()
            || self.color_picker.open.is_some()
            || self.prop_card.editing.is_some()
            || self.math_pop.is_some()
            || self.touches_raw_html_slot()
            || (self.caret_in_closed_block() && self.node_selection().is_none() && self.selection_range().is_none())
            || (self.library_root.is_some() && !self.focus.is_focused(window))
        {
            return;
        }
        self.stop_drag();
        // Typing `$` in Edit mode (when popover is enabled for inline formulas
        // and not escaped by `\`) opens the inline formula popover immediately.
        let cfg = crate::settings::current();
        if cfg.type_markdown
            && cfg.formula_edit.inline_uses_popover()
            && text == "$"
            && range_utf16.is_none()
            && self.marked.is_none()
            && self.cells.sel.is_none()
            && self.node_selection().is_none()
            && !self.doc.is_code(&self.caret.path)
            && !self.doc.is_frontmatter(&self.caret.path)
            && !self.doc.is_local_raw_block(&self.caret.path)
            && (self.block_gap.is_some() || !self.doc.is_math_display(&self.caret.path))
        {
            let can_open = if self.block_gap.is_some() {
                true
            } else {
                match self.sel() {
                    Some((s, e)) => s.path == e.path,
                    None => self.doc.flat(&self.caret.path).is_some_and(|f| {
                        !f.marks_at(self.caret.at).src && !self.stored_marks.unwrap_or(marklore_core::rules::inline_code_sides(&f, self.caret.at).0).code
                            && !crate::mathpop::is_escaped_dollar(&f.text, self.caret.at)
                    }),
                }
            };
            if can_open {
                let snap = self.snapshot();
                let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
                let (s, e) = self.sel().unwrap_or_else(|| (self.caret.clone(), self.caret.clone()));
                if let Some(c) = marklore_core::rules::insert_inline_formula(&mut self.doc, &s, &e) {
                    let lo = gap_block.map_or(s.path.block, |gb| gb.min(s.path.block));
                    let hi = gap_block.map_or(e.path.block + 1, |gb| (gb + 1).max(e.path.block + 1));
                    self.stored_marks = None;
                    self.anchor = None;
                    self.edited_span(lo, hi, cx);
                    self.open_math_inline(c.path, c.at, Some(snap), cx);
                    return;
                }
            }
        }
        self.commit_input(range_utf16, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_drag_move(cx);
        if self.editable && !(self.library_root.is_some() && !self.focus.is_focused(window)) {
            self.commit_pending_source(cx);
        }
        if !self.editable
            || self.modal_dialog.is_some()
            || self.link_box.is_some()
            || self.color_picker.open.is_some()
            || self.prop_card.editing.is_some()
            || self.math_pop.is_some()
            || self.touches_raw_html_slot()
            || (self.caret_in_closed_block() && self.node_selection().is_none() && self.selection_range().is_none())
            || (self.library_root.is_some() && !self.focus.is_focused(window))
        {
            return;
        }
        self.stop_drag();
        let clean: String = text.chars().filter(|&c| !matches!(c, '\n' | '\r')).collect();
        if clean.is_empty() {
            if let Some(composition) = self.composition_before.take() {
                self.restore(composition.before, cx);
            }
            return;
        }
        let mut over_node = None;
        let first = self.composition_before.is_none();
        if first {
            // A display formula's source uses the code editor's typing history.
            let joins_display_edit = self.is_math_open(&self.caret.path)
                && self.undo.recent_in(&self.caret.path);
            self.composition_before = Some(Composition { before: self.snapshot(), joins_display_edit });
            // The composition's step holds a block selected whole too.
            over_node = self.take_node_selection(NodeEdit::ReplaceInline);
        }
        self.type_over_cells();
        let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
        let (r, (mut lo, mut hi)) = self.input_range(range_utf16);
        if let Some((nlo, nhi)) = over_node {
            lo = lo.min(nlo);
            hi = hi.max(nhi);
        }
        if let Some(gb) = gap_block {
            lo = lo.min(gb);
            hi = hi.max(gb + 1);
        }
        let path = self.caret.path.clone();
        if first && self.stored_marks.is_none() {
            self.stored_marks = Some(marklore_core::rules::inline_code_sides(&self.flat(), r.start).0);
        }
        self.doc.delete_range(&path, r.start, r.end);
        let end = marklore_core::rules::insert_text_with_marks(&mut self.doc, &Caret { path: path.clone(), at: r.start }, &clean, self.stored_marks).at;
        self.marked = Some(r.start..end);
        let caret_at = match &new_selected_utf16 {
            Some(sel) => r.start + Self::from_utf16(&clean, sel.end),
            None => end,
        };
        self.caret = Caret { path, at: caret_at.min(end) };
        self.anchor = new_selected_utf16
            .map(|sel| Caret { path: self.caret.path.clone(), at: r.start + Self::from_utf16(&clean, sel.start) })
            .filter(|anchor| *anchor != self.caret);
        self.edited_span(lo, hi, cx);
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, _element: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let (bounds, lay) = self.active.as_ref()?;
        let f = self.flat();
        let r = Self::range_from_utf16(&f.text, &range_utf16);
        let rect = lay.rects(r.clone()).into_iter().next().unwrap_or_else(|| lay.caret_rect(r.start, self.upstream));
        Some(Bounds { origin: bounds.origin + rect.origin, size: rect.size })
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let (bounds, lay) = self.active.as_ref()?;
        let at = lay.index_for(p - bounds.origin);
        Some(Self::to_utf16(&self.flat().text, at))
    }
}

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
                100,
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
    fn clamp_char_boundary_and_to_utf16_handle_cjk_and_emoji() {
        let cjk = "中文"; // 3-byte chars: 0..3, 3..6
        assert_eq!(clamp_char_boundary(cjk, 0), 0);
        assert_eq!(clamp_char_boundary(cjk, 1), 0);
        assert_eq!(clamp_char_boundary(cjk, 2), 0);
        assert_eq!(clamp_char_boundary(cjk, 3), 3);
        assert_eq!(clamp_char_boundary(cjk, 4), 3);
        assert_eq!(clamp_char_boundary(cjk, 5), 3);
        assert_eq!(clamp_char_boundary(cjk, 99), 6);
        assert_eq!(Editor::to_utf16(cjk, 4), 1);

        let emoji = "a🎉b"; // 'a' 0..1, '🎉' 1..5 (2 UTF-16 units), 'b' 5..6
        assert_eq!(clamp_char_boundary(emoji, 1), 1);
        assert_eq!(clamp_char_boundary(emoji, 2), 1);
        assert_eq!(clamp_char_boundary(emoji, 3), 1);
        assert_eq!(clamp_char_boundary(emoji, 4), 1);
        assert_eq!(clamp_char_boundary(emoji, 5), 5);
        assert_eq!(Editor::to_utf16(emoji, 4), 1);
        assert_eq!(Editor::to_utf16(emoji, 5), 3);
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
