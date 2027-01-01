//! Read, Edit and Source modes, as Electron has them (`setMode` in
//! `src/app.js`; the "阅读 / 编辑 / 源码" switch in the toolbar,
//! `Ctrl+1` / `Ctrl+2` / `Ctrl+3`). Read shows the note as it reads, with
//! sections that fold (`sectionfold.rs`) and nothing to type into; Edit is
//! the editor; Source edits the file's text as it is (`source.rs`), and
//! leaving it reads the text again. A note the editor would not write back
//! byte for byte is never edited in the editor: Edit then edits its source,
//! with Electron's message, and it is saved as typed.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Div, Entity, InteractiveElement, KeyBinding, ListOffset, MouseButton,
    Window, actions, canvas, div, px,
};
#[cfg(feature = "shot")]
use gpui::{
    AnyWindowHandle, EntityInputHandler, Modifiers, MouseDownEvent, MouseUpEvent, PlatformInput,
};
use marklore_core::Document;
use marklore_core::i18n::t;
pub use marklore_core::srcmap::slot_offsets;

use crate::editor::Editor;
use crate::editor::hitmap::PaintRev;
use crate::sectionfold::{FoldState, Level};
use crate::shell::Shell;
use crate::source::SourceView;

#[path = "modes_sourcelink.rs"]
mod sourcelink;
use sourcelink::{SourceLayout, SourcePaneLink};

// `FoldAll`: Shift+click on the outline's fold button (no key).
actions!(modes, [ReadMode, EditMode, SourceMode, FoldLevel, UnfoldLevel, FoldAll]);

pub fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-1", ReadMode, None),
        KeyBinding::new("ctrl-2", EditMode, None),
        KeyBinding::new("ctrl-3", SourceMode, None),
        KeyBinding::new("alt-shift-[", FoldLevel, None),
        KeyBinding::new("alt-{", FoldLevel, None),
        KeyBinding::new("alt-shift-]", UnfoldLevel, None),
        KeyBinding::new("alt-}", UnfoldLevel, None),
    ]);
    crate::linkpreview::bind_keys(cx);
    crate::backlinks::bind_keys(cx);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Read,
    #[default]
    Edit,
    Source,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Read, Mode::Edit, Mode::Source];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Read => "read",
            Mode::Edit => "edit",
            Mode::Source => "source",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Read => t("阅读"),
            Mode::Edit => t("编辑"),
            Mode::Source => t("源码"),
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Mode::Read => t("阅读 · Ctrl+1"),
            Mode::Edit => t("编辑 · Ctrl+2"),
            Mode::Source => t("源码 · Ctrl+3"),
        }
    }
}

/// Electron's message when Edit takes a note's source instead.
pub const BLOCKED: &str = "这篇笔记含有编辑器还不能原样保留的写法，已改用源码栏编辑"; // i18n-key

/// Whether the editor writes `text` back as it is (each block of the file
/// read as one, and opening and saving gives the text again).
pub fn rich_ok(doc: &Document, text: &str) -> bool {
    doc.editable() && doc.saves_as(text)
}

/// The mode a request for `want` gives: Edit stays in Edit (showing the
/// source pane beside the preview with `BLOCKED` toast when `!rich_ok`,
/// matching Electron's `richBlocked`).
pub fn resolve(want: Mode, _rich_ok: bool) -> Mode {
    want
}

/// Where top-level block `block` starts in the text.
#[cfg(test)]
pub fn block_offset(doc: &Document, text_len: usize, block: usize) -> usize {
    let offsets = slot_offsets(doc, text_len);
    (0..=block.min(doc.blocks.len().saturating_sub(1)))
        .rev()
        .find_map(|b| doc.blocks.get(b).and_then(|e| e.origin))
        .and_then(|k| offsets.get(k).copied())
        .unwrap_or(0)
}

/// The top-level block holding text offset `at`.
#[cfg(test)]
pub fn block_at_offset(doc: &Document, text_len: usize, at: usize) -> usize {
    let offsets = slot_offsets(doc, text_len);
    (0..doc.blocks.len()).rev().find(|&b| doc.blocks[b].origin.and_then(|k| offsets.get(k)).is_some_and(|&o| o <= at)).unwrap_or(0)
}

pub(crate) struct SourceEntry {
    doc_rev: u64,
    /// The first laid-out position can differ from the requested one near EOF.
    top: Cell<Option<ListOffset>>,
    /// The source selection (anchor, head) as it opened: not moved, the way
    /// back leaves the editing view's own.
    sel: (usize, usize),
}

/// The undo step of one Source edit (`Editor::source_edited`): `old_len`
/// bytes at `at` replaced by `new_len`. `before_text` is the text before the
/// edit when the view has already changed it (an IME commit); `None` takes
/// the view's text before the edit is applied.
pub(crate) struct SourceUndo {
    pub(crate) kind: crate::sourcebuf::Kind,
    pub(crate) at: usize,
    pub(crate) old_len: usize,
    pub(crate) new_len: usize,
    pub(crate) now: std::time::Instant,
    pub(crate) before_sel: (usize, usize),
    pub(crate) before_text: Option<String>,
}

pub(crate) struct SourceMapCache {
    pub(crate) doc_rev: u64,
    pub(crate) text_len: usize,
    pub(crate) text: Rc<String>,
    pub(crate) ranges: Rc<Vec<std::ops::Range<usize>>>,
}

/// The revisions a note's text comes from (`Editor::text_key`).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TextKey {
    doc_rev: u64,
    saved_rev: u64,
    dirty: bool,
    typing: bool,
    /// What is typed so far and in which field.
    property: Option<(crate::propcard::PropEdit, String, String)>,
    formula: Option<(gpui::EntityId, String)>,
    /// With what is known of the folder and whether a rename is queued.
    title: Option<(gpui::EntityId, String, Option<crate::indexview::LoadStatus>, bool)>,
    source: Option<(gpui::EntityId, u64)>,
}

/// A note's mode and what goes with it.
pub struct ModeState {
    pub mode: Mode,
    /// Whether the editor writes the note back as it is.
    pub rich_ok: bool,
    /// Sticky per-tab blocked flag (Electron's `doc.richBlocked`).
    pub rich_blocked: bool,
    /// Which pane was interacted with last (`ActivePane::Preview` or `Source`).
    /// Written only here and through `set_last_pane`; read through `last_pane()`.
    last_pane: crate::editsplit::ActivePane,
    /// The note's text when the editor would not write it back: it is
    /// saved as it is, never from the editor's tree.
    pub verbatim: Option<String>,
    pub source: Option<Entity<SourceView>>,
    pub(crate) source_entry: Option<SourceEntry>,
    /// Source mode's text, for saving and the tabs without the view.
    pub source_text: Rc<RefCell<String>>,
    pub folds: FoldState,
    /// The `doc_rev` the Source text last matched; set with `source_synced`.
    last_synced_doc_rev: u64,
    pub(crate) sync_echo_guard: Cell<bool>,
    pub(crate) banner_suppressed: bool,
    /// Source text the tree has not taken yet. Written only in this module
    /// (`mark_source_pending`, `source_synced`); read through `source_pending()`.
    source_pending: bool,
    /// When the split's pending Source edits began; `None` whenever nothing is pending.
    edits_pending_since: Option<std::time::Instant>,
    /// Sync cost and layout handoff; private, through `ModeState`/`Editor`
    /// methods here (modes_sourcelink.rs).
    pub(crate) source_link: SourcePaneLink,
    pub(crate) source_map: RefCell<Option<SourceMapCache>>,
    pub(crate) press_arrival_rev: Option<u64>,
    /// Top-level indices under which this press's own edit may have moved
    /// paths. An empty range records an edit that kept the paths in place.
    pub(crate) press_change: Option<Range<usize>>,
    pub(crate) card_hit: Option<crate::editsplit::CardHit>,
    pub(crate) dropped_preview_click: Option<(MouseButton, usize)>,
    pub(crate) last_preview_click_count: usize,
    /// The note's own hitbox as last painted (`takes_press_at`).
    page_hit: RefCell<Option<gpui::Hitbox>>,
    pub(crate) window_live_resize: Cell<bool>,
    /// The next preview frame completes a width change and must not request another.
    pub(crate) width_follow_up: bool,
    /// The effective column width and badge rule last used for off-screen row height estimates.
    pub(crate) estimated_layout: Option<ColumnLayout>,
    /// The page height last used for them: diagrams, folded code and the space
    /// under the last row depend on it.
    pub(crate) estimated_page_h: f32,
    /// Pending height-estimate updates noted since the last frame.
    pub(crate) height_dirty: HeightDirty,
    pub(crate) source_focus: Option<gpui::FocusHandle>,
    pub(crate) source_list: Option<gpui::ListState>,
    pub(crate) source_toolbar: Cell<(usize, bool)>,
    /// True when `Editor::status` holds a save error message (avoids prefix-matching localized text).
    pub(crate) save_failed: bool,
    /// The reading pins of the last Edit/Read switch; written only in `set_mode`.
    return_pin: Option<ReturnPin>,
}

/// Effective text column width and badge margin rule a page was last estimated with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColumnLayout {
    pub list_w: f32,
    pub eff_col_w: f32,
    pub narrow_badge: bool,
}

impl ColumnLayout {
    pub(crate) fn differs(self, other: Self) -> bool {
        self.list_w != other.list_w
            || (self.eff_col_w - other.eff_col_w).abs() > 0.5
            || self.narrow_badge != other.narrow_badge
    }
}

/// A top-level block index in `Document::blocks`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DocBlock(pub(crate) usize);

fn remap_doc_block(b: DocBlock, lo: usize, old_hi: usize, new_hi: usize) -> Option<DocBlock> {
    if b.0 < lo {
        Some(b)
    } else if b.0 < old_hi {
        None
    } else {
        Some(DocBlock(b.0 - old_hi + new_hi))
    }
}

/// A replacement can leave two disjoint pieces of a pending interval.
fn retained_ranges(r: Range<usize>, lo: usize, old_hi: usize, new_hi: usize) -> impl Iterator<Item = Range<usize>> {
    let left = r.start..r.end.min(lo);
    let right = r.start.max(old_hi)..r.end;
    [
        (!left.is_empty()).then_some(left),
        (!right.is_empty()).then(|| right.start - old_hi + new_hi..right.end - old_hi + new_hi),
    ]
    .into_iter()
    .flatten()
}

/// Pending height-estimate updates collected between frames and flushed once
/// per frame in `Editor::flush_height_updates`.
#[derive(Default)]
pub(crate) struct HeightDirty {
    all: bool,
    viewport_h: bool,
    rows: Vec<DocBlock>,
    ranges: Vec<Range<DocBlock>>,
    list_ranges: Vec<Range<crate::motion::ListRow>>,
    keep_reading_blocks: Vec<DocBlock>,
    keep_reading_scroll_gen: Option<u64>,
    last_visible: Option<DocBlock>,
    last_fn_host: Option<DocBlock>,
    announced_ref_hash: Option<u64>,
    live_resized_all: bool,
    live_resized_vp_h: bool,
    live_resized_rows: Vec<DocBlock>,
}

impl HeightDirty {
    /// Drops all pending updates and cached tail markers when the whole note is replaced.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Moves or drops all noted document-block indices and ranges after replacing
    /// `lo..old_hi` with `lo..new_hi`.
    pub(crate) fn remap_edit(
        &mut self,
        lo: usize,
        old_hi: usize,
        new_hi: usize,
        pin: &mut Option<crate::quoteedit::ReadingPin>,
    ) {
        *pin = pin.take().and_then(|mut pin| {
            pin.path.block = remap_doc_block(DocBlock(pin.path.block), lo, old_hi, new_hi)?.0;
            Some(pin)
        });
        if lo == old_hi && lo == new_hi {
            return;
        }
        let rows = std::mem::take(&mut self.rows);
        self.rows = rows.into_iter().filter_map(|b| remap_doc_block(b, lo, old_hi, new_hi)).collect();
        let ranges = std::mem::take(&mut self.ranges);
        for r in ranges {
            self.ranges.extend(
                retained_ranges(r.start.0..r.end.0, lo, old_hi, new_hi)
                    .map(|part| DocBlock(part.start)..DocBlock(part.end)),
            );
        }
        let keep = std::mem::take(&mut self.keep_reading_blocks);
        self.keep_reading_blocks = keep
            .into_iter()
            .filter_map(|b| remap_doc_block(b, lo, old_hi, new_hi))
            .collect();
        if self.keep_reading_blocks.is_empty() {
            self.keep_reading_scroll_gen = None;
        }
        self.last_visible = self.last_visible.and_then(|b| remap_doc_block(b, lo, old_hi, new_hi));
        self.last_fn_host = self.last_fn_host.and_then(|b| remap_doc_block(b, lo, old_hi, new_hi));
        let live_rows = std::mem::take(&mut self.live_resized_rows);
        self.live_resized_rows = live_rows
            .into_iter()
            .filter_map(|b| remap_doc_block(b, lo, old_hi, new_hi))
            .collect();
    }

    pub(crate) fn mark_all(&mut self) {
        self.all = true;
    }

    pub(crate) fn set_announced_ref_hash(&mut self, hash: u64) {
        self.announced_ref_hash = Some(hash);
    }

    pub(crate) fn take_ref_hash_change(&mut self, hash: u64) -> bool {
        let changed = self.announced_ref_hash != Some(hash);
        self.announced_ref_hash = Some(hash);
        changed
    }

    pub(crate) fn mark_viewport_h(&mut self) {
        self.viewport_h = true;
    }

    fn note_keep_reading(&mut self, scroll_gen: u64, blocks: impl IntoIterator<Item = DocBlock>) {
        if self.keep_reading_scroll_gen.is_some_and(|g| g != scroll_gen) {
            self.keep_reading_blocks.clear();
        }
        self.keep_reading_scroll_gen = Some(scroll_gen);
        self.keep_reading_blocks.extend(blocks);
    }

    pub(crate) fn mark_row(&mut self, ix: DocBlock, keep_reading_gen: Option<u64>) {
        self.rows.push(ix);
        if let Some(scroll_gen) = keep_reading_gen {
            self.note_keep_reading(scroll_gen, [ix]);
        }
    }

    pub(crate) fn mark_range(&mut self, range: Range<DocBlock>, keep_reading_gen: Option<u64>) {
        if range.start < range.end {
            if let Some(scroll_gen) = keep_reading_gen {
                self.note_keep_reading(scroll_gen, (range.start.0..range.end.0).map(DocBlock));
            }
            self.ranges.push(range);
        }
    }

    pub(crate) fn mark_rows(&mut self, rows: impl IntoIterator<Item = DocBlock>, keep_reading_gen: Option<u64>) {
        for ix in rows {
            self.mark_row(ix, keep_reading_gen);
        }
    }

    pub(crate) fn mark_list_range(&mut self, range: Range<crate::motion::ListRow>) {
        if range.start < range.end {
            self.list_ranges.push(range);
        }
    }

    /// Only the splice of the actual index slots moves pending animation rows.
    pub(crate) fn remap_list_rows(&mut self, splice: Option<(usize, usize, usize)>) {
        use crate::motion::ListRow;
        let pending = std::mem::take(&mut self.list_ranges);
        if let Some((lo, old_hi, new_hi)) = splice {
            for r in pending {
                self.list_ranges.extend(
                    retained_ranges(r.start.0..r.end.0, lo, old_hi, new_hi)
                        .map(|part| ListRow(part.start)..ListRow(part.end)),
                );
            }
        }
    }

    pub(crate) fn clear_keep_reading_line(&mut self) {
        self.keep_reading_blocks.clear();
        self.keep_reading_scroll_gen = None;
    }

    pub(crate) fn take_keep_reading_line(&mut self) -> Option<(Vec<usize>, u64)> {
        let scroll_gen = self.keep_reading_scroll_gen.take()?;
        let blocks = std::mem::take(&mut self.keep_reading_blocks);
        if blocks.is_empty() {
            return None;
        }
        Some((blocks.into_iter().map(|b| b.0).collect(), scroll_gen))
    }

    pub(crate) fn set_last_visible(&mut self, last_visible: Option<usize>) -> Option<usize> {
        std::mem::replace(&mut self.last_visible, last_visible.map(DocBlock)).map(|b| b.0)
    }

    pub(crate) fn set_last_fn_host(&mut self, fn_host: Option<usize>) -> Option<usize> {
        std::mem::replace(&mut self.last_fn_host, fn_host.map(DocBlock)).map(|b| b.0)
    }

    pub(crate) fn record_live_all(&mut self) {
        self.live_resized_all = true;
    }

    pub(crate) fn record_live_vp_h(&mut self) {
        self.live_resized_vp_h = true;
    }

    pub(crate) fn record_live_rows(&mut self, rows: &[usize]) {
        self.live_resized_rows.extend(rows.iter().copied().map(DocBlock));
    }

    pub(crate) fn has_live_resized(&self) -> bool {
        self.live_resized_all || self.live_resized_vp_h || !self.live_resized_rows.is_empty()
    }

    pub(crate) fn requeue_live_resized(&mut self) {
        if std::mem::take(&mut self.live_resized_all) {
            self.all = true;
        }
        if std::mem::take(&mut self.live_resized_vp_h) {
            self.viewport_h = true;
        }
        if !self.live_resized_rows.is_empty() {
            self.rows.extend(self.live_resized_rows.drain(..));
        }
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.all
            || self.viewport_h
            || !self.rows.is_empty()
            || !self.ranges.is_empty()
            || !self.list_ranges.is_empty()
    }

    pub(crate) fn take(
        &mut self,
    ) -> (bool, bool, Vec<DocBlock>, Vec<Range<DocBlock>>, Vec<Range<crate::motion::ListRow>>) {
        (
            std::mem::take(&mut self.all),
            std::mem::take(&mut self.viewport_h),
            std::mem::take(&mut self.rows),
            std::mem::take(&mut self.ranges),
            std::mem::take(&mut self.list_ranges),
        )
    }
}

/// A switch back before the view has moved lands where the earlier mode was,
/// instead of on a line picked again in the other mode's wrapping.
pub(crate) struct ReturnPin {
    /// The mode the switch left, and the pin captured there.
    back_mode: Mode,
    back_pin: crate::quoteedit::ReadingPin,
    /// The pin the switch installed in the mode it entered.
    shown: crate::quoteedit::ReadingPin,
    doc_rev: u64,
}

/// The mode a note opens in. Electron opens every note in Read (`app.js` `mode: "read"`);
/// scripted runs open in Edit so the suites can type from their first step.
static OPEN_MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();

/// Called once at start: `true` for a `--script` run.
pub fn set_scripted(scripted: bool) {
    let _ = OPEN_MODE.set(if scripted { Mode::Edit } else { Mode::Read });
}

pub fn open_mode() -> Mode {
    OPEN_MODE.get().copied().unwrap_or(Mode::Read)
}

impl Default for ModeState {
    fn default() -> Self {
        ModeState {
            mode: open_mode(),
            rich_ok: true,
            rich_blocked: false,
            last_pane: crate::editsplit::ActivePane::Preview,
            verbatim: None,
            source: None,
            source_entry: None,
            source_text: Rc::default(),
            folds: FoldState::default(),
            last_synced_doc_rev: 0,
            sync_echo_guard: Cell::new(false),
            banner_suppressed: false,
            source_pending: false,
            edits_pending_since: None,
            source_link: SourcePaneLink::default(),
            source_map: RefCell::new(None),
            press_arrival_rev: None,
            press_change: None,
            card_hit: None,
            dropped_preview_click: None,
            last_preview_click_count: 0,
            page_hit: RefCell::new(None),
            window_live_resize: Cell::new(false),
            width_follow_up: false,
            estimated_layout: None,
            estimated_page_h: 0.0,
            height_dirty: HeightDirty::default(),
            source_focus: None,
            source_list: None,
            source_toolbar: Cell::new((0, false)),
            save_failed: false,
            return_pin: None,
        }
    }
}

pub(crate) fn preview_click_count_after_drop(
    dropped: Option<(MouseButton, usize)>,
    button: MouseButton,
    raw_count: usize,
) -> (usize, Option<(MouseButton, usize)>) {
    match dropped {
        Some((b, base)) if b == button && raw_count > base => (raw_count - base, Some((b, base))),
        _ => (raw_count, None),
    }
}

impl ModeState {
    /// A note as opened from `text`, given a precomputed round-trip check.
    pub fn opening_checked(ok: bool, text: &str) -> ModeState {
        ModeState {
            rich_ok: ok,
            rich_blocked: !ok,
            verbatim: (!ok).then(|| text.to_string()),
            ..Default::default()
        }
    }

    /// A note as opened from `text`.
    #[cfg(test)]
    pub fn opening(doc: &Document, text: &str) -> ModeState {
        Self::opening_checked(rich_ok(doc, text), text)
    }

    pub fn is_read(&self) -> bool {
        self.mode == Mode::Read && !self.banner_suppressed
    }

    pub fn is_source(&self) -> bool {
        self.mode == Mode::Source && self.source.is_some()
    }

    pub(crate) fn last_pane(&self) -> crate::editsplit::ActivePane {
        self.last_pane
    }

    /// The pane that actions in the split target from now on.
    pub(crate) fn set_last_pane(&mut self, pane: crate::editsplit::ActivePane) {
        self.last_pane = pane;
    }

    pub(crate) fn source_pending(&self) -> bool {
        self.source_pending
    }

    /// The Source text changed and the tree has yet to take it.
    pub(crate) fn mark_source_pending(&mut self) {
        self.source_pending = true;
    }

    /// The tree now matches the Source text at `doc_rev`: nothing is pending.
    pub(crate) fn source_synced(&mut self, doc_rev: u64) {
        self.source_pending = false;
        self.edits_pending_since = None;
        self.last_synced_doc_rev = doc_rev;
    }

    pub(crate) fn preview_press_rev(&self, doc_rev: u64) -> u64 {
        self.press_arrival_rev.unwrap_or(doc_rev)
    }

    pub(crate) fn begin_preview_press(
        &mut self,
        painted_doc_rev: u64,
        doc_rev: u64,
        button: MouseButton,
        raw_count: usize,
        in_preview: bool,
    ) -> Option<u64> {
        let rev = (!PaintRev::at(painted_doc_rev).is_stale(self.source_pending, doc_rev)).then_some(painted_doc_rev);
        self.press_arrival_rev = rev;
        self.press_change = None;
        let (effective, next_dropped) =
            preview_click_count_after_drop(self.dropped_preview_click, button, raw_count);
        if button != MouseButton::Left || effective != 2 || rev.is_none()
            || !self.card_hit.as_mut().is_some_and(|hit| hit.next_click(doc_rev))
        {
            self.card_hit = None;
        }
        self.dropped_preview_click = next_dropped;
        if in_preview {
            if rev.is_some() {
                self.last_preview_click_count = effective;
            } else {
                self.note_dropped_preview_press(button, raw_count);
            }
        }
        rev
    }

    pub(crate) fn has_active_preview_press(&self) -> bool {
        self.press_arrival_rev.is_some() || self.press_change.is_some()
    }

    pub(crate) fn has_preview_press_state(&self) -> bool {
        self.has_active_preview_press() || self.dropped_preview_click.is_some() || self.card_hit.is_some()
    }

    pub(crate) fn clear_non_preview_press(&mut self, button: MouseButton, raw_count: usize) {
        self.press_arrival_rev = None;
        self.press_change = None;
        self.card_hit = None;
        self.dropped_preview_click =
            preview_click_count_after_drop(self.dropped_preview_click, button, raw_count).1;
    }

    pub(crate) fn note_page_hit(&self, hit: gpui::Hitbox) {
        *self.page_hit.borrow_mut() = Some(hit);
    }

    pub(crate) fn end_preview_press(&mut self) {
        self.press_arrival_rev = None;
        self.press_change = None;
        // The drag still sees this paint, and a double click can span two paints.
    }

    /// Record the affected path range while the press is in progress.
    pub(crate) fn note_press_change(&mut self, paths: Range<usize>) {
        if self.press_arrival_rev.is_some() {
            self.press_change = Some(match self.press_change.take() {
                Some(prior) if paths.is_empty() => prior,
                Some(prior) if !prior.is_empty() => prior.start.min(paths.start)..prior.end.max(paths.end),
                _ => paths,
            });
        }
    }

    pub(crate) fn note_dropped_preview_press(&mut self, button: MouseButton, raw_count: usize) {
        self.dropped_preview_click = Some((button, raw_count));
        self.last_preview_click_count = 0;
    }

    pub(crate) fn preview_click_count(&self, button: MouseButton, raw_count: usize) -> usize {
        preview_click_count_after_drop(self.dropped_preview_click, button, raw_count).0
    }

    /// The Source view's toolbar state (heading level, composing), mirrored
    /// for the toolbar. True when it changed.
    pub(crate) fn mirror_source_toolbar(&self, state: (usize, bool)) -> bool {
        let changed = self.source_toolbar.get() != state;
        if changed {
            self.source_toolbar.set(state);
        }
        changed
    }

    /// The style and insets the split pane hands to the Source view for its
    /// next paint.
    pub(crate) fn hand_source_layout(&self, layout: SourceLayout) {
        self.source_link.hand_layout(layout);
    }

    pub(crate) fn take_source_layout(&self) -> Option<SourceLayout> {
        self.source_link.take_layout()
    }
}

impl Editor {
    /// Whether a press at `pos` is on the note as shown. Rows are painted past
    /// the note's edges, under the tab bar for one, and hear every press in the
    /// window; what lies over the note takes its own presses.
    pub(crate) fn takes_press_at(&self, pos: gpui::Point<gpui::Pixels>, window: &gpui::Window) -> bool {
        self.list.viewport_bounds().contains(&pos)
            && self.modes.page_hit.borrow().as_ref().is_none_or(|hit| hit.is_hovered_at(pos, window))
    }

    pub(crate) fn refresh_language(&mut self, cx: &mut Context<Self>) {
        use marklore_core::i18n::t;
        let find_ph = if self.modes.is_read() {
            t("在笔记中查找")
        } else {
            t("查找")
        };
        self.find_input
            .update(cx, |input, cx| input.set_placeholder(find_ph, cx));
        if let Some(f) = &self.find {
            f.replace_input
                .update(cx, |input, cx| input.set_placeholder(t("替换为"), cx));
        }
        self.link_input
            .update(cx, |input, cx| input.set_placeholder(t("链接地址"), cx));
        self.prop_key_input
            .update(cx, |input, cx| input.set_placeholder(t("属性名"), cx));
        self.prop_value_input
            .update(cx, |input, cx| input.set_placeholder(t("属性值"), cx));
        cx.notify();
    }

    pub(crate) fn pane_decision(&self) -> crate::editsplit::PaneDecision {
        let cfg = crate::settings::current();
        crate::editsplit::decide(
            self.modes.mode,
            cfg.rich_edit,
            cfg.edit_split,
            self.modes.rich_ok && !self.modes.rich_blocked,
            self.is_diff(),
        )
    }

    pub(crate) fn rich_active(&self) -> bool {
        self.pane_decision().rich_active
    }

    pub(crate) fn is_split_shown(&self) -> bool {
        self.pane_decision().source_pane_shown && self.modes.source.is_some()
    }

    pub(crate) fn rich_target(&self) -> bool {
        crate::editsplit::is_rich_target(self.pane_decision(), self.modes.last_pane)
    }

    /// Source view to receive toolbar / color / image actions when `richTarget()` is null.
    pub(crate) fn toolbar_source(&self) -> Option<Entity<SourceView>> {
        if self.modes.is_source() || (self.is_split_shown() && !self.rich_target()) {
            self.modes.source.clone()
        } else {
            None
        }
    }

    /// After `from_text`: opens the split source pane in Edit mode if `editSplit`,
    /// `!richEdit`, or `richBlocked` (showing `BLOCKED` toast for rich-blocked).
    pub(crate) fn modes_opened(&mut self, cx: &mut Context<Self>) {
        *self.modes.source_map.borrow_mut() = None;
        if !self.modes.rich_ok {
            self.modes.rich_blocked = true;
        }
        let d = self.pane_decision();
        self.editable = d.rich_active;
        if self.editable {
            self.clear_fm_card_caret_for_edit();
        }
        if d.source_pane_shown {
            let text = self.note_text();
            self.ensure_split_source(text, 0, cx);
        }
        if d.blocked_toast {
            self.show_toast(t(BLOCKED), cx);
        }
    }

    pub(crate) fn has_uncommitted_inline_edit(&self) -> bool {
        self.marked.is_some()
            || self.prop_card.editing.is_some()
            || self.math_pop.is_some()
            || self.has_pending_index_input()
    }

    /// A text patch can merge ordinary draft edits, but rebuilding the
    /// document would discard a live input session or its marked range.
    pub(crate) fn has_active_input(&self, cx: &App) -> bool {
        self.has_unfinished_index_title() || self.blocks_tree_patch(cx)
    }

    /// A title being typed is no part of the page's text, and its place follows the patch.
    pub(crate) fn blocks_tree_patch(&self, cx: &App) -> bool { self.has_non_title_input(cx) }

    /// Whether a write from outside (external change, tree operation, queued link repair)
    /// may replace this page whole.
    pub(crate) fn may_replace_from_outside(&self, cx: &App) -> bool {
        !crate::extsync::editor_dirty_for_sync(self, cx)
    }

    fn has_non_title_input(&self, cx: &App) -> bool {
        self.marked.is_some()
            || self.prop_card.editing.is_some()
            || self.math_pop.is_some()
            || self.index_view.as_ref().is_some_and(|ix| ix.new_page.is_some())
            || self.image_box_typed(cx)
            || self.modes.source.as_ref().is_some_and(|src| src.read(cx).marked.is_some())
    }

    /// Like `has_active_input`, except a non-queued index title field is allowed
    /// to survive a confirmed disk reload (it re-matches its entry or moves above the list).
    pub(crate) fn has_active_input_blocking_reload(&self, cx: &App) -> bool {
        self.has_non_title_input(cx) || self.title_edit().is_some_and(|te| te.renaming())
    }

    /// The note's text where it is kept as text: source mode, a difference and a note the
    /// editor would not write back. None when the note is the document's tree.
    fn text_kept_as_it_is(&self) -> Option<String> {
        if self.modes.is_source() || self.modes.source_pending {
            return Some(self.modes.source_text.borrow().clone());
        }
        if self.is_diff() {
            return Some(
                self.modes
                    .verbatim
                    .clone()
                    .unwrap_or_else(|| self.saved_text().clone()),
            );
        }
        if self.is_split_shown()
            && (!self.editable || self.modes.last_pane == crate::editsplit::ActivePane::Source)
        {
            let src_text = self.modes.source_text.borrow();
            if let Some(v) = &self.modes.verbatim {
                if v == &*src_text {
                    return Some(v.clone());
                }
            }
            return Some(src_text.clone());
        }
        self.modes.verbatim.clone()
    }

    /// The note's text as written so far, without what is still being typed in a field:
    /// what a change of the note starts from.
    pub(crate) fn written_text(&self) -> String {
        self.text_kept_as_it_is().unwrap_or_else(|| self.doc.save())
    }

    /// An index title belongs to its field until handed in. Other open
    /// inputs still participate in the page draft as they do on save.
    pub(crate) fn text_before_index_title(&self) -> Option<String> {
        self.text_kept_as_it_is()
            .or_else(|| self.pending_prop_note_text())
            .or_else(|| self.pending_math_note_text())
            .or_else(|| self.pending_footnote_note_text())
    }

    /// The page as saving writes it now, without the title still in its field.
    pub(crate) fn page_text(&self) -> String {
        self.text_before_index_title().unwrap_or_else(|| self.doc.save())
    }

    /// The note's text as saving writes it now, including a pending label.
    pub(crate) fn note_text(&self) -> String {
        self.text_before_index_title()
            .or_else(|| self.pending_index_title_note_text())
            .unwrap_or_else(|| self.doc.save())
    }

    /// Whether `saved` has everything typed so far, so that closing loses nothing.
    pub(crate) fn is_all_in(&self, saved: &str) -> bool {
        self.note_text() == saved && !self.has_unfinished_index_title()
    }

    /// Equal keys mean `note_text` and `has_changes` are what they were, a property, formula or
    /// title still being typed included.
    pub(crate) fn text_key(&self, cx: &App) -> TextKey {
        TextKey {
            doc_rev: self.doc_rev(),
            saved_rev: self.saved_rev(),
            dirty: self.is_dirty(),
            typing: self.has_uncommitted_inline_edit(),
            property: self.prop_card.typed(),
            formula: self.math_pop.as_ref().map(|p| p.typed()),
            title: self.title_edit().map(|te| {
                (
                    te.input().entity_id(),
                    te.text(),
                    self.index_view.as_ref().and_then(|ix| ix.folder.as_ref()).map(|f| f.status),
                    te.renaming(),
                )
            }),
            source: self.modes.source.as_ref().map(|s| (s.entity_id(), s.read(cx).edit_revision())),
        }
    }

    /// Whether the note can be saved (the editor's tree, or a text kept as it is).
    pub(crate) fn can_save(&self) -> bool {
        self.doc.editable()
            || self.modes.verbatim.is_some()
            || self.modes.is_source()
            || self.is_split_shown()
    }

    /// The note's text was replaced (read again, rewritten, taken from Source).
    pub(crate) fn modes_text_applied(&mut self, text: &str, cx: &mut Context<Self>) {
        self.locate = None;
        *self.modes.source_map.borrow_mut() = None;
        self.modes.rich_ok = !self.is_diff() && rich_ok(&self.doc, text);
        if !self.modes.rich_ok {
            self.modes.rich_blocked = true;
        }
        self.modes.verbatim =
            (self.is_diff() || !self.modes.rich_ok || self.modes.rich_blocked)
                .then(|| text.to_string());
        self.editable = self.rich_active();
        if !self.modes.sync_echo_guard.get() {
            self.modes.source_pending = false;
            self.modes.edits_pending_since = None;
            if let Some(src) = self.modes.source.clone() {
                if src.read(cx).text() != text {
                    src.update(cx, |s, cx| s.apply_from_rich(text, cx));
                } else {
                    src.update(cx, |s, _| s.cancel_pending_sync());
                }
            }
            self.modes.last_synced_doc_rev = self.doc_rev();
        }
        self.modes.folds.changed();
    }

    pub(crate) fn source_sync_delay(&self, now: std::time::Instant) -> std::time::Duration {
        if self.is_split_shown() {
            self.modes.source_link.split_sync_delay(self.modes.edits_pending_since, now)
        } else {
            crate::source::SYNC_DELAY
        }
    }

    /// One edit in Source mode or the split source pane, in one lease of the
    /// editor: `undo` is recorded against the view's text before `apply`
    /// changes it, then the toolbar mirror, dirty flag, find bar and active
    /// pane follow. Notifies only when one of them flipped, so steady-state
    /// typing does not re-render the editor. Returns how long the tree waits
    /// before it follows the text (`sync_from_source`).
    pub(crate) fn source_edited(
        &mut self,
        undo: Option<SourceUndo>,
        view: &mut SourceView,
        apply: impl FnOnce(&mut SourceView),
        cx: &mut Context<Self>,
    ) -> std::time::Duration {
        let undo_flipped = undo.is_some_and(|u| self.record_source_undo(u, || view.text().to_string()));
        self.clear_find_navigated();
        apply(view);
        let toolbar_flipped = self.modes.mirror_source_toolbar(view.toolbar_state());
        self.source_text_followed(cx);
        let split = self.is_split_shown();
        let pane_flipped = split && self.modes.last_pane != crate::editsplit::ActivePane::Source;
        if undo_flipped || toolbar_flipped || pane_flipped {
            cx.notify();
        }
        self.modes.source_pending = true;
        let now = std::time::Instant::now();
        if split {
            self.modes.last_pane = crate::editsplit::ActivePane::Source;
            self.modes.edits_pending_since.get_or_insert(now);
        }
        self.source_sync_delay(now)
    }

    /// The undo step of a Source edit: joins the open group when it can,
    /// else records one. True when undo or redo availability flipped.
    fn record_source_undo(&mut self, u: SourceUndo, text_before: impl FnOnce() -> String) -> bool {
        if self.undo.try_join_source_read(u.kind, u.at, u.old_len, u.new_len, u.now) {
            return false;
        }
        let before_text = u.before_text;
        self.record_source_edit(u.kind, u.at, u.old_len, u.new_len, u.now, u.before_sel, || {
            before_text.unwrap_or_else(text_before)
        })
    }

    /// The Source text changed: dirty follows it, and the find bar its matches.
    fn source_text_followed(&mut self, cx: &mut Context<Self>) {
        let dirty = *self.modes.source_text.borrow() != *self.saved_text();
        let dirty_changed = dirty != self.is_dirty();
        if dirty_changed {
            self.set_dirty(dirty);
        }
        let find_active = self.find.is_some();
        if find_active {
            self.on_find_doc_edited(cx);
        }
        if dirty_changed || find_active {
            cx.notify();
        }
    }

    /// The Source view was used (clicked, scrolled, pasted into): in the split
    /// it becomes the pane that actions target. True when that changed.
    pub(crate) fn source_pane_used(&mut self) -> bool {
        let split = self.is_split_shown();
        let flipped = split && self.modes.last_pane != crate::editsplit::ActivePane::Source;
        if split {
            self.modes.last_pane = crate::editsplit::ActivePane::Source;
        }
        flipped
    }

    /// The Source caret moved without an edit: the toolbar mirror takes the
    /// view's `toolbar` state, the open undo step closes and the split's
    /// active pane follows.
    pub(crate) fn source_caret_moved(&mut self, toolbar: (usize, bool), cx: &mut Context<Self>) {
        let toolbar_flipped = self.modes.mirror_source_toolbar(toolbar);
        self.clear_find_navigated();
        self.seal_source_undo();
        let pane_flipped = self.source_pane_used();
        if (toolbar_flipped && (self.modes.is_source() || self.is_split_shown())) || pane_flipped {
            cx.notify();
        }
    }

    /// Ends any held Source drag without re-entering `Editor::update`.
    pub(crate) fn finish_source_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(src) = self.modes.source.clone() else { return false };
        let (was, toolbar) = src.update(cx, |s, cx| s.finish_drag_for_editor(cx));
        if let Some(toolbar) = toolbar {
            self.source_caret_moved(toolbar, cx);
        }
        was
    }

    /// The editor changed the Source text itself (the find bar's replace,
    /// after recording its undo step): the tree is due to follow the text.
    pub(crate) fn source_replaced(&mut self) {
        self.modes.source_pending = true;
        self.source_pane_used();
        let dirty = *self.modes.source_text.borrow() != *self.saved_text();
        self.set_dirty(dirty);
    }

    /// Commits any pending un-debounced source edit regardless of current focus
    /// or whether the split pane is already being torn down.
    pub(crate) fn commit_pending_source(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.modes.source_pending {
            return false;
        }
        if let Some(src) = self.modes.source.clone() {
            src.update(cx, |s, _| s.cancel_pending_sync());
        }
        self.sync_from_source_now(cx);
        true
    }

    /// Typing paused in Source mode or split source pane: the editor's tree
    /// and preview follow the text.
    pub(crate) fn sync_from_source(&mut self, cx: &mut Context<Self>) {
        if !self.modes.source_pending && !self.modes.is_source() && !self.is_split_shown() {
            return;
        }
        self.sync_from_source_now(cx);
    }

    fn sync_from_source_now(&mut self, cx: &mut Context<Self>) {
        let t0 = std::time::Instant::now();
        let text = self.modes.source_text.borrow().clone();
        self.modes.source_pending = false;
        self.modes.edits_pending_since = None;
        self.modes.sync_echo_guard.set(true);
        self.adopt_text(&text, cx);
        self.modes.last_synced_doc_rev = self.doc_rev();
        self.modes.sync_echo_guard.set(false);
        self.modes.source_link.record_sync_cost(t0.elapsed().as_secs_f32() * 1000.0);
    }

    /// Takes what is being composed in Source into the note before its tab is left.
    pub(crate) fn end_source_composition(&mut self, cx: &mut Context<Self>) {
        if self.commit_source_composition_to_undo(cx) {
            self.commit_pending_source(cx);
        }
    }

    fn commit_source_composition_to_undo(&mut self, cx: &mut Context<Self>) -> bool {
        let committed_ime = self
            .modes
            .source
            .clone()
            .and_then(|src| src.update(cx, |s, cx| s.commit_composition_for_editor(cx)));
        let Some(edit) = committed_ime else {
            return false;
        };
        self.record_source_edit(
            edit.kind,
            edit.at,
            edit.old_len,
            edit.new_len,
            std::time::Instant::now(),
            edit.before_sel,
            || edit.before_text,
        );
        self.modes.source_pending = true;
        true
    }

    /// What is being composed in the body becomes its text. This comes before anything that moves
    /// the places of the body, by which the composed text is found.
    pub(crate) fn end_body_composition(&mut self, cx: &mut Context<Self>) {
        self.end_source_composition(cx);
        self.finish_composition(cx);
    }

    /// Commits every open field except an index title (shared by Save and Save As).
    pub(crate) fn commit_non_title_edits(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.end_body_composition(cx);
        self.commit_image_box(cx);
        match window {
            Some(w) => self.commit_prop_edit_only(false, w, cx),
            None => _ = self.commit_prop_edit_quiet(cx),
        }
        self.commit_open_footnote();
        self.flush_source_before_save(cx);
        self.finish_math_pop(true, cx);
        self.take_away_emptied_frontmatter(cx);
    }

    pub(crate) fn commit_edits_quiet(&mut self, cx: &mut Context<Self>) {
        self.commit_non_title_edits(None, cx);
        self.commit_index_title_edit_quiet(cx);
    }

    /// Flushes any pending un-debounced source-pane edit before saving.
    pub(crate) fn flush_source_before_save(&mut self, cx: &mut Context<Self>) {
        self.commit_source_composition_to_undo(cx);
        if !self.commit_pending_source(cx)
            && (self.modes.is_source()
                || (self.is_split_shown()
                    && (!self.editable || self.modes.last_pane == crate::editsplit::ActivePane::Source)))
        {
            self.sync_from_source_now(cx);
        }
    }

    pub(crate) fn record_source_edit(
        &mut self,
        kind: crate::sourcebuf::Kind,
        at: usize,
        old_len: usize,
        new_len: usize,
        now: std::time::Instant,
        before_sel: (usize, usize),
        before_text: impl FnOnce() -> String,
    ) -> bool {
        let before_undo = !self.undo.past.is_empty();
        let before_redo = self.undo.can_redo(self.doc_rev());
        if !self.undo.join_source(kind, at, old_len, new_len, now) {
            let mut snap = self.snapshot();
            snap.blocks.clear();
            snap.raw_text = Some(before_text());
            snap.source_sel = Some(before_sel);
            self.undo.push(snap);
        }
        let after_undo = !self.undo.past.is_empty();
        let after_redo = self.undo.can_redo(self.doc_rev());
        before_undo != after_undo || before_redo != after_redo
    }

    pub(crate) fn seal_source_undo(&mut self) {
        self.undo.close_source_group();
    }

    pub(crate) fn travel_from_source(
        &mut self,
        redo: bool,
        cur_text: &str,
        cur_sel: (usize, usize),
        cx: &mut Context<Self>,
    ) -> Option<(String, Option<(usize, usize)>)> {
        if self.is_generated_index() {
            return None;
        }
        self.undo.redo_steps(self.doc_rev());
        loop {
            if self.travel_rename(redo, cx) {
                return None;
            }
            let s = if redo { self.undo.future.pop() } else { self.undo.past.pop() }?;
            let target = self.undo.snapshot_text(&s, &self.doc);
            if target == cur_text {
                continue;
            }
            let mut here = self.snapshot();
            here.blocks.clear();
            here.raw_text = Some(cur_text.to_string());
            here.source_sel = Some(cur_sel);
            if let Some(op) = s.index_page_op {
                here.index_page_op = self.apply_index_page_op_for_snapshot(op, cx);
            }
            if redo {
                self.undo.push(here);
            } else {
                self.undo.future.push(here);
            }
            self.modes.source_pending = false;
            self.modes.edits_pending_since = None;
            self.modes.sync_echo_guard.set(true);
            self.clear_image_on_history(cx);
            self.clear_find_navigated();
            self.replace_whole_document_text_from_source(&target, cx);
            self.modes.last_synced_doc_rev = self.doc_rev();
            self.modes.sync_echo_guard.set(false);
            self.undo.moved_to(self.doc_rev());
            return Some((target, s.source_sel));
        }
    }

    /// One step of the history kept as text: the block at the top of the view
    /// stays there, also when the step adds or removes blocks above it.
    pub(crate) fn apply_raw_undo_snapshot(
        &mut self,
        s: crate::undo::Snapshot,
        raw: String,
        here: &mut crate::undo::Snapshot,
        cx: &mut Context<Self>,
    ) {
        self.clear_image_on_history(cx);
        if let Some(src) = &self.modes.source {
            let b = &src.read(cx).buf;
            here.source_sel = Some((b.anchor, b.head));
        }
        if self.is_index_view() || s.index_line.is_some() || s.index_page_op.is_some() {
            here.index_page_op = self.restore_index_snapshot(raw, s.index_line, s.index_page_op, cx);
        } else {
            let dirty = raw != *self.saved_text();
            let mut top = self.list.logical_scroll_top();
            let shown: Vec<_> = self.doc.blocks.iter().skip(top.item_ix).map(|e| e.block.clone()).collect();
            self.apply_document_text(raw, dirty, cx);
            if let Some(above) = self.doc.blocks.len().checked_sub(shown.len())
                && self.doc.blocks.iter().skip(above).zip(&shown).all(|(e, b)| e.block == *b)
            {
                top.item_ix = above;
            }
            self.list.scroll_to(top);
            if s.source_sel.is_none() {
                self.caret = self.sanitize_caret_cached(s.caret);
                self.anchor = s.anchor.and_then(|a| self.sanitize_anchor_cached(a));
                self.block_gap = s.block_gap;
                self.drop_stray_gap();
                let is_quote = |b: usize| matches!(self.doc.blocks.get(b), Some(e) if matches!(e.block, marklore_core::Block::Quote(_)));
                self.quote_gap = s.quote_gap.filter(|(b, _)| is_quote(*b));
            }
        }
        if let (Some((a, h)), Some(src)) = (s.source_sel, self.modes.source.clone()) {
            src.update(cx, |v, cx| {
                v.buf.move_to(a, false);
                v.buf.move_to(h, true);
                cx.notify();
            });
        }
    }

    /// Whether `sync_rich_to_source` has anything to do: split shown, rich
    /// side editable, a tree revision the pane has not seen, no Source edit
    /// pending. Shell's editor observer asks this with a read after every
    /// notify and updates the editor only when it is true: gpui-fast counts
    /// every update as a write, and retained subtrees that read the editor
    /// are built again after one.
    pub(crate) fn rich_to_source_due(&self) -> bool {
        self.is_split_shown()
            && self.editable
            && !self.modes.source_pending
            && !self.modes.sync_echo_guard.get()
            && self.doc_rev() != self.modes.last_synced_doc_rev
            && self.modes.source.is_some()
    }

    /// Pushes rich-editor changes immediately into the split source pane,
    /// when `rich_to_source_due`.
    pub(crate) fn sync_rich_to_source(&mut self, cx: &mut Context<Self>) {
        if !self.rich_to_source_due() {
            return;
        }
        let Some(src) = self.modes.source.clone() else {
            return;
        };
        let text = self.doc.save();
        self.modes.last_synced_doc_rev = self.doc_rev();
        self.modes.last_pane = crate::editsplit::ActivePane::Preview;
        src.update(cx, |s, cx| s.apply_from_rich(&text, cx));
    }

    fn adopt_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let same = match &self.modes.verbatim {
            Some(v) => v == text,
            None => self.doc.save() == text,
        };
        if !same {
            self.replace_whole_document_text_from_source(text, cx);
        }
        self.refresh_dirty(text);
    }

    fn create_source_view(&mut self, text: String, at: usize, cx: &mut Context<Self>) -> Entity<SourceView> {
        let shared = self.modes.source_text.clone();
        let weak = cx.weak_entity();
        let style = self.style.clone();
        let plain_text = self.is_diff();
        let mut focus_out = None;
        let mut list_out = None;
        let view = cx.new(|cx| {
            let mut v = SourceView::new(weak, text, shared, style, false, plain_text, cx);
            v.show_offset(at);
            focus_out = Some(v.focus.clone());
            list_out = Some(v.list.clone());
            v
        });
        self.modes.source = Some(view.clone());
        self.modes.source_focus = focus_out;
        self.modes.source_list = list_out;
        self.modes.source_toolbar.set((0, false));
        self.modes.last_synced_doc_rev = self.doc_rev();
        view
    }

    fn ensure_split_source(&mut self, text: String, at: usize, cx: &mut Context<Self>) {
        if self.modes.source.is_none() {
            let _ = self.create_source_view(text, at, cx);
        }
    }

    fn open_source(&mut self, text: String, at: usize, cx: &mut Context<Self>) {
        let _ = self.create_source_view(text, at, cx);
        self.modes.source_entry = None;
        self.modes.mode = Mode::Source;
        self.editable = false;
    }

    pub(crate) fn apply_edit_split_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.mode != Mode::Edit || self.is_diff() {
            return;
        }
        let had_source = self.modes.source.is_some();
        let was_editable = self.editable;
        let d = self.pane_decision();
        if !d.rich_active && was_editable {
            // What is typed in an open field is written only while the note can be edited.
            self.leave_tab(window, cx);
        }
        self.editable = d.rich_active;
        if self.editable {
            self.clear_fm_card_caret_for_edit();
        }
        if d.source_pane_shown {
            if !had_source {
                let text = self.written_text();
                let top = self.list.logical_scroll_top().item_ix;
                let at = self.source_offset_for_block(top, text.len());
                self.ensure_split_source(text, at, cx);
            }
            if !d.rich_active && was_editable && self.focus.is_focused(window) {
                if let Some(src) = &self.modes.source {
                    let f = src.read(cx).focus.clone();
                    window.focus(&f, cx);
                }
            }
            if d.blocked_toast && (!had_source || was_editable) {
                self.show_toast(t(BLOCKED), cx);
            }
        } else if had_source {
            self.locate = None;
            self.commit_source_composition_to_undo(cx);
            if self.modes.source_pending || self.modes.last_pane == crate::editsplit::ActivePane::Source {
                if !self.commit_pending_source(cx) {
                    self.sync_from_source_now(cx);
                }
            } else {
                self.sync_rich_to_source(cx);
            }
            self.stop_source_scrolling(cx);
            if let Some(src) = self.modes.source.take() {
                if src.read(cx).focus.is_focused(window) {
                    window.focus(&self.focus, cx);
                }
            }
            self.modes.last_pane = crate::editsplit::ActivePane::Preview;
        }
        self.note_heights_all();
        self.find_follows_view(false, window, cx);
        cx.notify();
    }

    pub(crate) fn set_location_highlight(
        &mut self,
        loc: crate::editsplit::PreviewLocation,
        scroll: bool,
        cx: &mut Context<Self>,
    ) {
        let task = crate::editsplit::spawn_location_highlight_task(cx);
        self.locate = Some(crate::editsplit::LocationHighlight::new(loc, scroll, task));
        cx.notify();
    }

    /// Serialized document text and top-level block byte ranges cached per `doc_rev`.
    pub(crate) fn cached_source_map(&self) -> (Rc<String>, Rc<Vec<std::ops::Range<usize>>>) {
        let verbatim_len = self.modes.verbatim.as_ref().map(String::len);
        if let Some(hit) = self.modes.source_map.borrow().as_ref()
            && hit.doc_rev == self.doc_rev()
            && verbatim_len.is_none_or(|len| hit.text_len == len)
        {
            return (hit.text.clone(), hit.ranges.clone());
        }
        let (text, ranges) = if let Some(v) = &self.modes.verbatim {
            let r = crate::editsplit::block_source_ranges(&self.doc, v);
            (Rc::new(v.clone()), Rc::new(r))
        } else if self.doc.editable() {
            let (saved, r) = self.doc.save_with_ranges();
            (Rc::new(saved), Rc::new(r))
        } else {
            let saved = self.doc.save();
            let r = crate::editsplit::block_source_ranges(&self.doc, &saved);
            (Rc::new(saved), Rc::new(r))
        };
        *self.modes.source_map.borrow_mut() = Some(SourceMapCache {
            doc_rev: self.doc_rev(),
            text_len: text.len(),
            text: text.clone(),
            ranges: ranges.clone(),
        });
        (text, ranges)
    }

    pub(crate) fn sync_source_dblclick_to_preview(
        &mut self,
        src_range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_split_shown() || self.doc.blocks.is_empty() {
            return;
        }
        let src_dirty = self.modes.source_pending || {
            let (cached_text, _) = self.cached_source_map();
            let text = self.modes.source_text.borrow();
            cached_text.len() != text.len() || *cached_text != *text
        };
        if src_dirty && !self.commit_pending_source(cx) {
            self.sync_from_source(cx);
        }
        let (text, ranges) = self.cached_source_map();
        let Some(loc) = crate::editsplit::source_range_to_preview_location_with_ranges(
            &self.doc,
            &text,
            &ranges,
            src_range,
        ) else {
            return;
        };
        let path = loc.path().clone();
        self.reveal_path_for_navigation(&path);
        self.cancel_reveal();
        self.smooth_scroll.cancel();
        let block = self
            .block_to_list_item(path.block)
            .unwrap_or_else(|| path.block.min(self.list.item_count().saturating_sub(1)));
        self.list.scroll_to(ListOffset {
            item_ix: block,
            offset_in_item: px(0.0),
        });
        self.set_location_highlight(loc, true, cx);
    }

    /// The editing view's selection (anchor, head) as offsets in the source `text`,
    /// by the split's mapping (`cached_source_map`). `None` where it gives
    /// no text place: a picture, table cells, a block or the whole note selected, a gap.
    fn rich_sel_in_source(&self, text: &str) -> Option<(usize, usize)> {
        if self.node_selection().is_some() || self.cells.sel.is_some() || self.image_owns_selection()
            || self.block_gap.is_some() || self.quote_gap.is_some()
        {
            return None;
        }
        let (mapped, ranges) = self.cached_source_map();
        if mapped.as_str() != text {
            return None;
        }
        let offset = |c: &marklore_core::edit::Caret| {
            let c = crate::editor::sanitize_caret(&self.doc, c.clone());
            crate::editsplit::caret_source_offset(&self.doc, text, &ranges, &c)
        };
        let head = offset(&self.caret)?;
        Some((self.anchor.as_ref().map_or(Some(head), |a| offset(a))?, head))
    }

    /// Puts the source selection at `sel` (anchor, head) without moving the page,
    /// and notes how the source opened.
    fn enter_source(&mut self, sel: Option<(usize, usize)>, cx: &mut Context<Self>) {
        let Some(src) = self.modes.source.clone() else { return };
        let sel = src.update(cx, |s, cx| {
            if let Some((anchor, head)) = sel {
                s.buf.move_to(anchor, false);
                s.buf.move_to(head, true);
                cx.notify();
            }
            (s.buf.anchor, s.buf.head)
        });
        self.modes.source_entry = Some(SourceEntry { doc_rev: self.doc_rev(), top: Cell::new(None), sel });
    }

    /// Puts the editing view's selection where the source one (anchor, head in
    /// `text`) stands, by the split's mapping, without moving the page; as it was
    /// where an end falls on no text (a picture, a rule, a table's rows).
    fn carry_source_sel(&mut self, text: &str, (anchor, head): (usize, usize), cx: &mut Context<Self>) {
        let (mapped, ranges) = self.cached_source_map();
        if mapped.as_str() != text {
            return;
        }
        let caret = |at: usize| match crate::editsplit::source_range_to_preview_location_with_ranges(&self.doc, text, &ranges, at..at)? {
            crate::editsplit::PreviewLocation::Text { path, range } => {
                // The glyph found stands before `at` at a line's end: the caret goes after it.
                let back = crate::editsplit::preview_path_range_to_source_range_with_ranges(&self.doc, text, &ranges, &path, range.start..range.start);
                let flat = if back.is_some_and(|r| r.start >= at) { range.start } else { range.end };
                Some(marklore_core::edit::Caret { path, at: flat })
            }
            crate::editsplit::PreviewLocation::Block { .. } => None,
        };
        let (Some(a), Some(h)) = (caret(anchor), caret(head)) else { return };
        self.move_to_opts(a, false, false, false, cx);
        if anchor != head {
            self.move_to_opts(h, false, true, false, cx);
        }
    }

    /// Switches the note to `want` (the switch, `Ctrl+1/2/3`, `mode` in scripts).
    pub(crate) fn set_mode(&mut self, want: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal() { return; }
        if self.is_diff() && want == Mode::Edit { return; }
        if self.is_generated_index() && want != Mode::Read {
            if want == Mode::Edit {
                self.request_create_index_for_generated(window, cx);
                return;
            }
            self.show_toast(t("自动生成的目录为只读视图"), cx);
            return;
        }
        let from = self.modes.mode;
        if from == want || self.index_title_keeps(window, cx) { return; }
        self.finish_drag(cx);
        let in_find_bar = self.find_bar_focused(window, cx);
        self.leave_image_box(cx);
        self.locate = None;
        self.commit_source_composition_to_undo(cx);
        self.undo.close();
        self.close_editing_tools(window, cx);
        self.close_ctx_menu(false, window, cx);
        self.close_color_picker(false, window, cx);
        self.clear_focused_link(cx);
        self.stop_scrolling();
        self.stop_source_scrolling(cx);
        self.cancel_reveal();
        self.zoom_pin = None;
        self.clear_reading_pin();
        if from == Mode::Source {
            let Some(src) = self.modes.source.clone() else { return };
            let _ = self.commit_pending_source(cx);
            let (text, source_top, byte, sel) = {
                let s = src.read(cx);
                (s.text().to_string(), s.list.logical_scroll_top(), s.top_offset(), (s.buf.anchor, s.buf.head))
            };
            self.adopt_text(&text, cx);
            let to = resolve(want, self.modes.rich_ok);
            let entry = self.modes.source_entry.take();
            let top = if entry.as_ref().is_some_and(|entry| {
                entry.doc_rev == self.doc_rev() && entry.top.get().is_none_or(|top| top == source_top)
            }) {
                // The rich list retains its block and exact sub-block offset
                // while Source is open, even if Source had to clamp at EOF.
                self.list.logical_scroll_top()
            } else {
                ListOffset {
                    item_ix: self.block_for_source_offset(byte, text.len()),
                    offset_in_item: px(0.0),
                }
            };
            self.find = None;
            self.modes.mode = to;
            self.modes.folds.fresh = true;
            if let Some(ix) = &mut self.index_view {
                ix.mark_dirty();
            }
            let d = self.pane_decision();
            self.editable = d.rich_active;
            if self.editable {
                self.clear_fm_card_caret_for_edit();
                if to == Mode::Edit && entry.is_none_or(|e| e.doc_rev != self.doc_rev() || e.sel != sel) {
                    self.carry_source_sel(&text, sel, cx);
                }
            }
            if d.source_pane_shown {
                self.modes.last_synced_doc_rev = self.doc_rev();
                self.modes.last_pane = if d.rich_active {
                    crate::editsplit::ActivePane::Preview
                } else {
                    crate::editsplit::ActivePane::Source
                };
                if d.blocked_toast {
                    self.show_toast(t(BLOCKED), cx);
                }
                let focus = if d.rich_active {
                    self.focus.clone()
                } else {
                    src.read(cx).focus.clone()
                };
                window.focus(&focus, cx);
            } else {
                self.modes.source = None;
                window.focus(&self.focus, cx);
            }
            if to == Mode::Read {
                self.reveal_block(top.item_ix);
            }
            self.note_heights_all();
            self.list.scroll_to(top);
            if self.index_view.as_ref().is_some_and(|ix| !ix.subfolders.is_empty()) {
                self.notify_shell_follow_disk(cx);
            }
            cx.notify();
            return;
        }
        match resolve(want, self.modes.rich_ok) {
            Mode::Source => {
                self.find = None;
                if from == Mode::Edit && self.is_split_shown() {
                    let pending_src = self.modes.source_pending;
                    if pending_src {
                        self.commit_pending_source(cx);
                    }
                    self.leave_tab(window, cx);
                    // Worked in the editing pane: its caret goes along.
                    let carry = self.editable && self.modes.last_pane == crate::editsplit::ActivePane::Preview;
                    if !pending_src {
                        if self.editable
                            && (self.modes.last_pane == crate::editsplit::ActivePane::Preview
                                || self.doc_rev() != self.modes.last_synced_doc_rev)
                        {
                            self.sync_rich_to_source(cx);
                        } else {
                            self.sync_from_source(cx);
                        }
                    }
                    let sel = self.modes.source.clone().filter(|_| carry).and_then(|s| self.rich_sel_in_source(s.read(cx).text()));
                    self.modes.mode = Mode::Source;
                    self.editable = false;
                    self.enter_source(sel, cx);
                    if let Some(src) = &self.modes.source {
                        let f = src.read(cx).focus.clone();
                        window.focus(&f, cx);
                    }
                } else {
                    self.leave_tab(window, cx);
                    let text = self.note_text();
                    let top = self.list.logical_scroll_top().item_ix;
                    let at = self.source_offset_for_block(top, text.len());
                    let sel = if from == Mode::Edit { self.rich_sel_in_source(&text) } else { None };
                    self.open_source(text, at, cx);
                    self.enter_source(sel, cx);
                    if let Some(src) = &self.modes.source {
                        let f = src.read(cx).focus.clone();
                        window.focus(&f, cx);
                    }
                }
                if self.index_view.as_mut().is_some_and(|ix| {
                    std::mem::replace(&mut ix.outline_slots_rev, u64::MAX) != u64::MAX
                }) {
                    let block_counts: std::collections::HashMap<usize, usize> = self
                        .backlinks
                        .targets
                        .iter()
                        .map(|t| (t.block_ix, t.own_count))
                        .collect();
                    let cur_anchor_mode = crate::settings::current().outline_anchors;
                    self.outline_items = Rc::new(marklore_core::outline::extract_outline_with_anchors(
                        &self.doc,
                        cur_anchor_mode.to_core(),
                        &block_counts,
                    ));
                    self.outline_dirty = true;
                    self.reset_spy_cache();
                    self.emit_event(crate::editor::EditorEvent::OutlineItems(self.outline_items.clone()), cx);
                }
                if self.index_view.as_ref().is_some_and(|ix| !ix.subfolders.is_empty()) {
                    self.notify_shell_follow_disk(cx);
                }
            }
            to => {
                let was_split = self.is_split_shown();
                let mut mode_pin = self.capture_mode_reading_pin();
                let mut back_pin = self
                    .modes
                    .return_pin
                    .take()
                    .filter(|r| r.back_mode == to && r.doc_rev == self.doc_rev() && self.reading_pin_holds(&r.shown))
                    .map(|r| r.back_pin);
                if self.bubble.focus.is_focused(window) {
                    window.focus(&self.focus, cx);
                }
                self.bubble.clear_shown();
                if to == Mode::Read {
                    if self.is_split_shown() {
                        let before_rev = self.doc_rev();
                        self.flush_source_before_save(cx);
                        if self.doc_rev() != before_rev {
                            mode_pin = None;
                        }
                        self.modes.source = None;
                    }
                    let boxed = self.math_pop.as_ref().map(|p| p.target.path().block);
                    let count = self.doc.blocks.len();
                    let had_card = self.doc.has_frontmatter();
                    self.leave_tab(window, cx);
                    if self.doc.blocks.len() != count {
                        back_pin = None;
                    }
                    // A formula box left empty takes its block along: the line read below it keeps its place.
                    if let (Some(ix), Some(pin)) = (boxed, &mut mode_pin)
                        && pin.path.block > ix
                    {
                        pin.path.block = (pin.path.block + self.doc.blocks.len()).saturating_sub(count);
                        self.cancel_reveal_if_caret();
                    } else if had_card
                        && !self.doc.has_frontmatter()
                        && let Some(pin) = &mut mode_pin
                    {
                        // So does the line read below properties emptied in their source.
                        pin.path.block = pin.path.block.saturating_sub(1);
                    }
                    self.anchor = None;
                }
                self.modes.mode = to;
                self.modes.folds.fresh = true;
                let d = self.pane_decision();
                self.editable = d.rich_active;
                if self.editable {
                    self.clear_fm_card_caret_for_edit();
                }
                if d.source_pane_shown {
                    let text = self.note_text();
                    let top = self.list.logical_scroll_top().item_ix;
                    let at = self.source_offset_for_block(top, text.len());
                    self.ensure_split_source(text, at, cx);
                    self.modes.last_pane = if d.rich_active {
                        crate::editsplit::ActivePane::Preview
                    } else {
                        crate::editsplit::ActivePane::Source
                    };
                    if !d.rich_active {
                        if let Some(src) = &self.modes.source {
                            let f = src.read(cx).focus.clone();
                            window.focus(&f, cx);
                        }
                    } else {
                        window.focus(&self.focus, cx);
                    }
                    if d.blocked_toast {
                        self.show_toast(t(BLOCKED), cx);
                    }
                }
                if to == Mode::Read {
                    self.reveal_block(self.list.logical_scroll_top().item_ix);
                }
                self.note_heights_all();
                if let Some(fresh) = mode_pin {
                    let pin = back_pin.unwrap_or_else(|| fresh.clone());
                    self.modes.return_pin = Some(ReturnPin {
                        back_mode: from,
                        back_pin: fresh,
                        shown: pin.clone(),
                        doc_rev: self.doc_rev(),
                    });
                    self.install_mode_reading_pin(pin, was_split != self.is_split_shown());
                }
                self.find_follows_view(in_find_bar, window, cx);
            }
        }
        cx.notify();
    }

    /// Source mode's frame: the source view (focus moved into it) and the
    /// toast, with the editor's keys for the mode and zoom.
    /// In Edit split preview mode (`!self.editable`), temporarily masks
    /// `mode = Mode::Read` so `editor/render.rs` skips its developer status banner;
    /// `render_editing_toolbar` restores `Mode::Edit` before `Editor::render` finishes.
    pub(crate) fn render_source(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.modes.mode == Mode::Edit && !self.editable && self.is_split_shown() {
            self.modes.mode = Mode::Read;
            self.modes.banner_suppressed = true;
            return None;
        }
        let src = self.modes.source.clone().filter(|_| self.modes.mode == Mode::Source)?;
        let style = self.style.clone();
        let inset = px(self.source_toolbar_inset(window));
        let cover = px(self.toolbar_note_top(window));
        self.modes.hand_source_layout((style, inset, cover));
        let entry_probe = self.modes.source_entry.as_ref().filter(|entry| entry.top.get().is_none()).and_then(|_| {
            let editor = cx.entity();
            let list = self.modes.source_list.clone()?;
            Some(canvas(
                move |_, _, cx| {
                    if let Some(entry) = &editor.read(cx).modes.source_entry {
                        entry.top.set(Some(list.logical_scroll_top()));
                    }
                },
                |_, _, _, _| {},
            ).absolute())
        });
        if self.focus.is_focused(window)
            && let Some(f) = self.modes.source_focus.clone()
        {
            window.defer(cx, move |w, cx| w.focus(&f, cx));
        }
        let save_banner = self
            .modes
            .save_failed
            .then(|| (crate::theme::palette().danger, self.status.clone()));
        let el = div()
            .key_context("Editor")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(crate::theme::palette().bg)
            .font(crate::shell_style::ui_font(cx))
            .map(|d| editor_actions(d, cx))
            .on_action(cx.listener(|e, _: &crate::editor::Save, w, cx| {
                if !e.has_l3_modal() { e.request_save(w, cx); }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::ZoomIn, _, cx| {
                if !e.has_l3_modal() { e.step_body_size(1, cx); }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::ZoomOut, _, cx| {
                if !e.has_l3_modal() { e.step_body_size(-1, cx); }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::ZoomReset, _, cx| {
                if !e.has_l3_modal() { e.step_body_size(0, cx); }
            }))
            // Find over the text, with the editor's bar (`find.rs`, `source.rs`).
            .on_action(cx.listener(|e, _: &crate::editor::OpenFind, w, cx| {
                if !e.has_l3_modal() { e.open_find(w, cx); }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::FindNext, w, cx| {
                if !e.has_l3_modal() && e.find.is_some() {
                    e.step_find(true, w, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::FindPrev, w, cx| {
                if !e.has_l3_modal() && e.find.is_some() {
                    e.step_find(false, w, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &crate::editor::CloseFind, w, cx| {
                if e.has_l3_modal() { return; }
                if e.find.is_some() {
                    e.close_find(w, cx);
                } else if !e.try_index_escape(w, cx) {
                    cx.propagate();
                }
            }))
            .when(!self.shell_modal_open(), |d| d.child({
                let dismiss_ed = cx.entity();
                canvas(
                    |area, window, _| window.insert_hitbox(area, gpui::HitboxBehavior::Normal),
                    move |_, hit, window, _cx| {
                        let dismiss_ed = dismiss_ed.clone();
                        window.on_mouse_event(move |ev: &gpui::MouseDownEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Capture {
                                return;
                            }
                            let (has_dialog, has_menu, ctx_hit, has_float, in_view) = {
                                let e = dismiss_ed.read(cx);
                                (
                                    e.has_l3_modal(),
                                    e.ctx_menu.is_some(),
                                    e.ctx_menu_contains(ev.position),
                                    e.has_dismissible_float(cx),
                                    hit.is_hovered(window),
                                )
                            };
                            if has_dialog {
                                return;
                            }
                            if has_float {
                                let restore_focus = ev.button != MouseButton::Right && in_view;
                                dismiss_ed.update(cx, |e, cx| {
                                    e.dismiss_floats(
                                        crate::ctxmenu::FloatDismiss::ForPress {
                                            pos: ev.position,
                                            in_view,
                                            restore_focus,
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            }
                            if has_menu && !ctx_hit {
                                dismiss_ed.update(cx, |e, cx| {
                                    e.close_ctx_menu(in_view, window, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            }))
            .when_some(save_banner, |d, (color, text)| {
                let sm = crate::shell_style::ui_scale().sm;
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
            .children(self.render_unlisted_title(cx))
            .child(div().relative().flex_1().min_h_0().flex().flex_col()
                .child(div().flex_1().min_h_0().child(src.cached(gpui::StyleRefinement::default().size_full())))
                .children(entry_probe)
                .children(self.render_editing_toolbar(window, cx))
                .children(self.render_find_bar(window, cx))
                .children(self.render_color_picker(window, cx))
                .when(!self.has_l3_modal(), |d| d.children(self.render_ctx_menu(window, cx))))
            .children(self.render_own_l3_modals(window, cx))
            .children(self.render_toolbar_form(window, cx))
            .children(self.render_toast(cx))
            .into_any_element();
        Some(el)
    }

    pub(crate) fn sync_scale_factor(&mut self, dpr: f32) {
        if (dpr - self.style.dpr).abs() > 0.001 {
            self.style.dpr = dpr;
            let cfg = crate::settings::current();
            let next_weight = cfg.body_font_weight_px(dpr);
            if next_weight != self.style.font.weight {
                self.style.font.weight = next_weight;
                self.active = None;
                self.places.clear();
                self.places_rev = 0;
                self.note_heights_all();
            }
        }
    }

    pub(crate) fn set_window_live_resize(&self, active: bool, cx: &App) {
        self.modes.window_live_resize.set(active);
        self.images.read(cx).set_defer_svg_raster(active);
        self.list.set_live_resize(active);
        self.list.pause_idle_measure(active);
        if let Some(src) = &self.modes.source {
            src.read(cx).list.set_live_resize(active);
        }
    }

    pub(crate) fn settle_window_resize(&mut self, clear_list_live: bool, cx: &mut Context<Self>) {
        if clear_list_live {
            self.modes.window_live_resize.set(false);
            let _ = self.images.read(cx).set_defer_svg_raster(false);
            self.list.set_live_resize(false);
            self.list.pause_idle_measure(false);
            if let Some(src) = &self.modes.source {
                src.read(cx).list.set_live_resize(false);
            }
        }
        cx.notify();
    }

    pub(crate) fn can_toggle_task(&self) -> bool {
        can_toggle_task_for(
            self.marked.is_some(),
            self.is_generated_index(),
            self.is_diff(),
            self.modes.is_source(),
        )
    }

    /// Updates state after toggling a task box without calling `request_reveal`
    /// or remeasuring blocks between the task and the caret.
    pub(crate) fn finish_task_toggle(&mut self, block: usize, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        self.bump_rev();
        *self.modes.source_map.borrow_mut() = None;
        if self.is_split_shown()
            && !self.modes.source_pending
            && !self.modes.sync_echo_guard.get()
            && self.doc_rev() != self.modes.last_synced_doc_rev
            && let Some(src) = self.modes.source.clone()
        {
            let text = self.modes.verbatim.clone().unwrap_or_else(|| self.doc.save());
            self.modes.last_synced_doc_rev = self.doc_rev();
            self.modes.last_pane = crate::editsplit::ActivePane::Preview;
            self.modes.sync_echo_guard.set(true);
            src.update(cx, |s, cx| s.apply_from_rich(&text, cx));
            self.modes.sync_echo_guard.set(false);
        }
        self.refresh_dirty(&self.written_text());
        self.undo.ended(&self.caret);
        self.active = None;
        self.upstream = false;
        let hi = (block + 1).min(self.doc.blocks.len());
        let lo = block.min(hi.saturating_sub(1));
        self.blocks_edited(lo, hi, hi);
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn toggle_task(&mut self, list_path: &marklore_core::edit::TextPath, item_ix: usize, cx: &mut Context<Self>) {
        if !self.can_toggle_task() {
            return;
        }
        if self.modes.source_pending {
            self.commit_pending_source(cx);
        }
        self.stored_marks = None;
        if let Some(before) = self.modes.verbatim.clone() {
            let Some(origin) = self.doc.blocks.get(list_path.block).and_then(|e| e.origin) else {
                return;
            };
            let Some(range) = verbatim_slot_span(&self.doc, &before, origin) else {
                return;
            };
            let Some(orig_block) = self.doc.blocks.get(list_path.block).map(|e| e.block.clone()) else {
                return;
            };
            let Some(next_text) = self.doc.mutate_opt(|doc| {
                if !doc.toggle_task(list_path, item_ix) {
                    return None;
                }
                let next_block = &doc.blocks[list_path.block].block;
                let out = patch_verbatim_task_toggle(
                    &before,
                    range,
                    &orig_block,
                    next_block,
                    doc.ref_defs_arc(),
                );
                if out.is_none() {
                    doc.blocks[list_path.block].block = orig_block;
                }
                out
            }) else {
                return;
            };
            let mut snap = self.snapshot();
            snap.blocks.clear();
            snap.raw_text = Some(before);
            self.push_undo(snap);
            self.modes.verbatim = Some(next_text);
            self.finish_task_toggle(list_path.block, cx);
            return;
        }
        self.checkpoint_isolated();
        if self.doc.mutate_if(|doc| doc.toggle_task(list_path, item_ix)) {
            self.finish_task_toggle(list_path.block, cx);
        }
    }

    /// `face` is a task's box, drawn: a press ticks it off.
    pub(crate) fn wrap_task_box(
        &self,
        this: &Entity<Editor>,
        list_path: &marklore_core::edit::TextPath,
        item_ix: usize,
        done: bool,
        face: Div,
        window: &mut Window,
    ) -> AnyElement {
        let n = f32::from(self.style.size);
        let r = (0.15 * n).max(2.0);
        let hits = self.task_hits.clone();
        let hit_path = list_path.clone();
        let ed = this.clone();
        let click_path = list_path.clone();
        let paint_rev = self.doc_rev();
        let interactive = self.can_toggle_task();
        let p = crate::theme::palette();
        let task_id: gpui::ElementId =
            gpui::SharedString::from(format!("task-box-{list_path:?}-{item_ix}")).into();
        let overlay = interactive
            .then(|| crate::motion::current_hover_overlay(window))
            .flatten();
        let hover_rec = overlay.as_ref().map(|ov| {
            let fk = crate::motion::OverlayKey::Tag(task_id.clone(), "frame");
            let wk = crate::motion::OverlayKey::Tag(task_id.clone(), "wash");
            let (idle_border, hover_border, wash_color, wash_alpha, wash_inset) = if done {
                (self.style.caret, p.accent_hover, gpui::black(), 0.14, 0.0)
            } else {
                (p.task_box_border, p.accent, p.accent, 0.10, 1.0)
            };
            ov.upsert(
                &fk,
                crate::motion::HoverVisual::Frame {
                    idle_border,
                    hover_border,
                    radius: r,
                    plain_tb: false,
                    soft_shadow: false,
                    details_shadow: false,
                },
                crate::motion::BUTTON_TINT,
                true,
                false,
            );
            ov.upsert(
                &wk,
                crate::motion::HoverVisual::Wash {
                    color: wash_color,
                    max_alpha: wash_alpha,
                    radius: r,
                    expand_x: 0.0,
                    inset: wash_inset,
                },
                crate::motion::BUTTON_TINT,
                true,
                false,
            );
            (ov.clone(), fk, wk)
        });
        let face = face
            .id(task_id)
            .relative()
            .when(interactive, |d| {
                let d = d
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        ed.update(cx, |e, cx| {
                            if !e.preview_hit_is_stale(paint_rev) {
                                e.toggle_task(&click_path, item_ix, cx);
                            }
                        });
                    });
                if overlay.is_none() {
                    if done {
                        d.hover(move |s| s.bg(p.accent_hover).border_color(p.accent_hover))
                    } else {
                        d.hover(move |s| s.border_color(p.accent))
                    }
                } else {
                    d
                }
            })
            .child(
                canvas(
                    move |bounds, window, _| {
                        if let Some((ov, fk, wk)) = &hover_rec {
                            let hb = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
                            ov.record_hitbox(fk, hb.id);
                            ov.record_hitbox(wk, hb.id);
                        }
                    },
                    move |bounds, _, _, _| {
                        hits.borrow_mut().push((hit_path.clone(), item_ix, bounds));
                    },
                )
                .absolute()
                .inset_0(),
            );
        if self.task_box_is_selected(list_path, item_ix) {
            div()
                .rounded(px((0.2 * n).max(2.0)))
                .bg(self.style.selection)
                .p(px(1.0))
                .child(face)
                .into_any_element()
        } else {
            face.into_any_element()
        }
    }
}

fn can_toggle_task_for(marked: bool, generated_index: bool, diff: bool, source_mode: bool) -> bool {
    !marked && !generated_index && !diff && !source_mode
}

fn verbatim_slot_span(doc: &Document, before: &str, origin: usize) -> Option<Range<usize>> {
    let slots = doc.slots();
    if !slots.last().is_some_and(|s| s.span.end + s.gap.len() == before.len()) {
        return None;
    }
    let slot = slots.get(origin)?;
    if slot.text.is_none() {
        return None;
    }
    before.get(slot.span.clone())?;
    Some(slot.span.clone())
}

fn patch_verbatim_task_toggle(
    before: &str,
    range: Range<usize>,
    orig_block: &marklore_core::Block,
    next_block: &marklore_core::Block,
    ref_defs: &std::sync::Arc<marklore_core::refdefs::RefDefs>,
) -> Option<String> {
    let slice = before.get(range.clone())?;
    let merged = marklore_core::read::with_ref_defs_arc(ref_defs, || {
        let plain_orig = marklore_core::write::write_with(orig_block, false);
        let plain_next = marklore_core::write::write_with(next_block, false);
        if let Some(m) = marklore_core::merge::splices(slice, &plain_orig, &plain_next)
            .into_iter()
            .find(|cand| marklore_core::write::reads_as(cand, next_block))
        {
            return Some(m);
        }
        let esc_orig = marklore_core::write::write_block(orig_block);
        let esc_next = marklore_core::write::write_block(next_block);
        marklore_core::merge::splices(slice, &esc_orig, &esc_next)
            .into_iter()
            .find(|cand| marklore_core::write::reads_as(cand, next_block))
    })?;
    if merged == slice || merged.len() != slice.len() {
        return None;
    }
    Some(format!("{}{merged}{}", &before[..range.start], &before[range.end..]))
}

/// The mode and fold keys on the editor's root (both its frames).
pub(crate) fn editor_actions(d: Div, cx: &mut Context<Editor>) -> Div {
    fn can_tab_links(e: &Editor, w: &Window) -> bool {
        e.modes.is_read()
            && e.focus.is_focused(w)
            && !e.has_l3_modal()
            && e.ctx_menu.is_none()
            && e.find.is_none()
            && e.link_box.is_none()
            && e.backlinks.card.is_none()
            && !e.breadcrumb.has_open_menu()
    }
    fn card_focused(e: &Editor, w: &Window, cx: &App) -> bool {
        e.note_peek().is_some_and(|pk| pk.read(cx).is_card_focused(w))
    }
    d.on_action(cx.listener(|e, _: &ReadMode, w, cx| {
            if !e.has_l3_modal() { e.set_mode(Mode::Read, w, cx); }
        }))
        .on_action(cx.listener(|e, _: &EditMode, w, cx| {
            if !e.has_l3_modal() { e.set_mode(Mode::Edit, w, cx); }
        }))
        .on_action(cx.listener(|e, _: &SourceMode, w, cx| {
            if !e.has_l3_modal() { e.set_mode(Mode::Source, w, cx); }
        }))
        .on_action(cx.listener(|e, _: &crate::find::OpenReplace, w, cx| {
            if !e.has_l3_modal() { e.open_find_replace(w, cx); }
        }))
        .on_action(cx.listener(|e, _: &FoldLevel, _, cx| {
            if !e.has_l3_modal() && !e.fold_level(Level::Collapse, cx) {
                cx.propagate();
            }
        }))
        .on_action(cx.listener(|e, _: &UnfoldLevel, _, cx| {
            if !e.has_l3_modal() && !e.fold_level(Level::Expand, cx) {
                cx.propagate();
            }
        }))
        .on_action(cx.listener(|e, _: &FoldAll, _, cx| {
            if !e.has_l3_modal() { e.fold_level(Level::CollapseAll, cx); }
        }))
        .on_action(cx.listener(|e, _: &crate::htmlclip::CopyRendered, _, cx| {
            if !e.has_l3_modal() { e.copy_rendered(cx); }
        }))
        .on_action(cx.listener(|e, _: &crate::htmlclip::PastePlain, _, cx| {
            if !e.has_l3_modal() { e.paste_plain_clipboard(cx); }
        }))
        .capture_action(cx.listener(|e, _: &crate::editor::Tab, w, cx| {
            if card_focused(e, w, cx) || (can_tab_links(e, w) && e.step_focused_link(false, w, cx)) {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|e, _: &crate::editor::ShiftTab, w, cx| {
            if card_focused(e, w, cx) || (can_tab_links(e, w) && e.step_focused_link(true, w, cx)) {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|e, _: &crate::editor::Enter, w, cx| {
            if card_focused(e, w, cx)
                || (can_tab_links(e, w)
                    && e.prose_peek.has_focused_link()
                    && e.open_focused_link(crate::editor::OpenDisposition::Default, w, cx))
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|e, _: &crate::editor::ModEnter, w, cx| {
            if can_tab_links(e, w) && e.open_focused_link(crate::editor::OpenDisposition::NewTab, w, cx) {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|e, _: &crate::editor::CloseFind, w, cx| {
            if e.is_preview_visible(cx) && !e.is_preview_pinned(cx) {
                e.dismiss_link_preview_and_refocus(w, cx);
                cx.stop_propagation();
            }
        }))
        .on_mouse_down(MouseButton::Left, cx.listener(|e, _, _, cx| {
            e.clear_focused_link(cx);
        }))
}

/// The same keys with the focus elsewhere in the window (the library, the outline).
pub(crate) fn shell_actions<E: InteractiveElement>(d: E, cx: &mut Context<Shell>) -> E {
    fn with(s: &mut Shell, cx: &mut Context<Shell>, f: impl FnOnce(&mut Editor, &mut Context<Editor>)) {
        if s.blocks_shell_keys(cx) {
            return;
        }
        if let Some(ed) = s.editor().cloned() {
            ed.update(cx, f);
        }
    }
    d.on_action(cx.listener(|s, _: &ReadMode, w, cx| with(s, cx, |e, cx| e.set_mode(Mode::Read, w, cx))))
        .on_action(cx.listener(|s, _: &EditMode, w, cx| with(s, cx, |e, cx| e.set_mode(Mode::Edit, w, cx))))
        .on_action(cx.listener(|s, _: &SourceMode, w, cx| with(s, cx, |e, cx| e.set_mode(Mode::Source, w, cx))))
        .on_action(cx.listener(|s, _: &FoldLevel, _, cx| with(s, cx, |e, cx| {
            e.fold_level(Level::Collapse, cx);
        })))
        .on_action(cx.listener(|s, _: &UnfoldLevel, _, cx| with(s, cx, |e, cx| {
            e.fold_level(Level::Expand, cx);
        })))
        .on_action(cx.listener(|s, _: &FoldAll, _, cx| with(s, cx, |e, cx| {
            e.fold_level(Level::CollapseAll, cx);
        })))
}

/// The "阅读 / 编辑 / 源码" switch in the top bar (Electron's `.modes`):
/// a `bg` well with a `line` edge; the current mode on a `hover` pill in
/// the accent.
pub(crate) fn visible_modes_for(is_diff: bool, is_gen: bool, show_source: bool) -> impl Iterator<Item = Mode> {
    Mode::ALL.into_iter().filter(move |&m| match m {
        Mode::Read => true,
        Mode::Edit => !is_diff,
        Mode::Source => !is_gen && (show_source || is_diff),
    })
}

pub(crate) const SEGMENT_MIN: f32 = 48.0;

/// Idle colours of a mode-switch segment: text colour, and ground when `on`
/// (unless an animated indicator pill paints the ground).
pub(crate) fn segment_look(on: bool, animated_pill: bool) -> (gpui::Hsla, Option<gpui::Hsla>) {
    let p = crate::theme::palette();
    (
        if on { p.accent } else { p.muted },
        (on && !animated_pill).then_some(p.hover),
    )
}

/// The segments of the mode switch for `(is_diff, is_gen, show_source)` at `ui`,
/// each with its width: the label between its paddings, and never less than `SEGMENT_MIN`.
pub(crate) fn mode_switch_segments(
    is_diff: bool,
    is_gen: bool,
    show_source: bool,
    ui: crate::shell_style::UiScale,
    window: &Window,
    cx: &App,
) -> (Vec<Mode>, Vec<f32>) {
    use crate::shell_style::{chrome_text_width, space};
    visible_modes_for(is_diff, is_gen, show_source)
        .map(|m| {
            let label = chrome_text_width(m.label(), ui.sm, window, cx);
            (m, (label + 2.0 * space::S2).max(SEGMENT_MIN))
        })
        .unzip()
}

/// The segments of the switch for this note, each with its width: the label
/// between its paddings, and never less than `SEGMENT_MIN`.
fn switch_segments(ed: &Editor, window: &Window, cx: &App) -> (Vec<Mode>, Vec<f32>) {
    let show_source = crate::settings::with_current(|s| s.show_source_button);
    mode_switch_segments(
        ed.is_diff(),
        ed.is_generated_index(),
        show_source,
        crate::shell_style::ui_scale(),
        window,
        cx,
    )
}

/// Width of `mode_switch`, its padding and edge included.
pub(crate) fn mode_switch_width(editor: &Entity<Editor>, window: &Window, cx: &App) -> f32 {
    use crate::shell_style::{space, tabs};
    let (_, widths) = switch_segments(editor.read(cx), window, cx);
    widths.iter().sum::<f32>() + 2.0 * (space::INSET_HAIR + tabs::BORDER)
}

pub(crate) fn mode_switch(editor: Option<&Entity<Editor>>, window: &Window, cx: &App) -> Option<AnyElement> {
    use crate::shell_style::{radius, space};
    let ed = editor?.clone();
    let ed_r = ed.read(cx);
    let current = ed_r.modes.mode;
    let (visible, widths) = switch_segments(ed_r, window, cx);
    let ui = crate::shell_style::ui_scale();
    let p = crate::theme::palette();
    let sm = ui.sm;
    let animate = crate::motion::enabled(cx);
    let indicator = visible.iter().position(|&m| m == current);
    let segment = |(m, width): (Mode, f32)| {
        let on = m == current;
        let ed = ed.clone();
        let label = m.label();
        #[cfg(feature = "shot")]
        crate::script::i18n::record_chrome(&format!("mode:{}", m.name()), label);
        let (ink, ground) = segment_look(on, animate);
        div()
            .id(("mode-switch", m as usize))
            .h_full()
            .w(px(width))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius::SM))
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .font_weight(sm.weight)
            .text_color(ink)
            .when_some(ground, |d, ground| d.bg(ground))
            .when(!on, |d| d.cursor_pointer().hover(move |s| s.text_color(p.ink)).active(move |s| s.bg(p.pressed)))
            .tooltip(crate::tooltip::Tooltip::text(m.tip()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| ed.update(cx, |e, cx| e.set_mode(m, window, cx)))
            .child(label)
    };
    Some(
        div()
            .id("mode-switch")
            .relative()
            .flex_none()
            .h(px(ui.row_h))
            .p(px(space::INSET_HAIR))
            .flex()
            .items_center()
            .rounded(px(radius::SM))
            .bg(p.bg)
            .border_1()
            .border_color(p.line)
            .when_some(indicator.filter(|_| animate), |d, ix| {
                d.child(crate::motion::segment_indicator(ix, widths.clone(), p.hover))
            })
            .children(visible.into_iter().zip(widths).map(segment))
            .into_any_element(),
    )
}

/// Script steps: `mode read|edit|source`, `mode-state`, `sections`,
/// `fold <n>` / `unfold <n>` (no number: all), `fold-level`,
/// `unfold-level`, `fold-all`, `click-section <n> marker|rail|summary`,
/// `source-state`, `source-caret <offset>`, `source-select <a> <b>`,
/// `source-text`, `source-compose <text>`.
#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "mode" | "mode-state" | "mode-blocked" | "sections" | "fold" | "unfold" | "fold-level" | "unfold-level" | "fold-all" | "click-section" | "source-state" | "source-text" | "source-caret" | "source-select" | "source-compose" => Some(handle.entity(cx).cloned().and_then(|ed| script_step(ed, (*handle).into(), cmd, arg, cx))),
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(ed: Entity<Editor>, any: AnyWindowHandle, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    let update = |cx: &mut App, f: &mut dyn FnMut(&mut Editor, &mut Window, &mut Context<Editor>) -> Result<String, String>| {
        cx.update_window(any, |_, w, cx| ed.update(cx, |e, cx| f(e, w, cx))).map_err(|e| e.to_string())?
    };
    let source = |cx: &App| ed.read(cx).modes.source.clone().ok_or_else(|| "not in Source mode".to_string());
    match cmd {
        "mode" => {
            let m = Mode::parse(arg.trim()).ok_or_else(|| format!("expected read, edit or source, got {arg:?}"))?;
            update(cx, &mut |e, w, cx| {
                e.set_mode(m, w, cx);
                Ok(format!("mode={}", e.modes.mode.name()))
            })
        }
        "mode-state" => {
            let e = ed.read(cx);
            Ok(format!(
                "mode={} rich_ok={} editable={} dirty={} verbatim={} toast={:?}",
                e.modes.mode.name(),
                e.modes.rich_ok,
                e.editable,
                e.is_dirty(),
                e.modes.verbatim.is_some(),
                e.img_insert.toast.clone().unwrap_or_default()
            ))
        }
        // Opens the note again as one the editor would not write back as it
        // is (none of the test notes is): the path a real one takes.
        "mode-blocked" => update(cx, &mut |e, w, cx| {
            if e.modes.mode == Mode::Source {
                e.set_mode(Mode::Edit, w, cx);
            }
            e.modes.rich_ok = false;
            e.modes.rich_blocked = true;
            e.modes.verbatim = Some(e.note_text());
            e.modes_opened(cx);
            Ok(format!("mode={}", e.modes.mode.name()))
        }),
        "sections" => update(cx, &mut |e, _, _| Ok(crate::sectionfold::sections_state(e))),
        "fold" | "unfold" => {
            let fold = cmd == "fold";
            update(cx, &mut |e, _, cx| crate::sectionfold::script_fold(e, fold, arg, cx))
        }
        "fold-level" | "unfold-level" | "fold-all" => {
            let step = match cmd {
                "fold-level" => Level::Collapse,
                "unfold-level" => Level::Expand,
                _ => Level::CollapseAll,
            };
            update(cx, &mut |e, _, cx| Ok(format!("changed={}", e.fold_level(step, cx))))
        }
        "click-section" => {
            let mut it = arg.split_whitespace();
            let n: usize = it.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("expected section number, got {arg:?}"))?;
            let target = it.next().unwrap_or("marker").to_string();
            let position = update(cx, &mut |e, _, _| crate::sectionfold::marker_point(e, n.wrapping_sub(1), &target).map(|p| format!("{} {}", f32::from(p.x), f32::from(p.y))))?;
            let v: Vec<f32> = position.split(' ').filter_map(|s| s.parse().ok()).collect();
            let position = gpui::point(px(v[0]), px(v[1]));
            let modifiers = Modifiers::default();
            cx.update_window(any, |_, w, cx| {
                w.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false }), cx);
                w.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count: 1 }), cx);
            })
            .map_err(|e| e.to_string())?;
            Ok(format!("at {:.0},{:.0}", v[0], v[1]))
        }
        "source-state" => {
            let s = source(cx)?;
            Ok(crate::source::state(s.read(cx)))
        }
        "source-text" => {
            let s = source(cx)?;
            Ok(format!("{:?}", s.read(cx).text()))
        }
        "source-caret" | "source-select" => {
            let s = source(cx)?;
            let v: Vec<usize> = arg.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let (a, b) = match v[..] {
                [a] => (a, a),
                [a, b] => (a, b),
                _ => return Err(format!("expected offsets, got {arg:?}")),
            };
            cx.update_window(any, |_, _, cx| {
                s.update(cx, |s, cx| {
                    s.buf.move_to(a, false);
                    s.buf.move_to(b, true);
                    cx.notify();
                });
                let _ = ed.update(cx, |_, cx| cx.notify());
            })
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        "source-compose" => {
            let s = source(cx)?;
            cx.update_window(any, |_, w, cx| s.update(cx, |s, cx| s.replace_and_mark_text_in_range(None, arg, None, w, cx))).map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        _ => Err(format!("unknown mode step {cmd:?}")),
    }
}

/// `type` in scripts when the note is in Source mode or the split source pane
/// is active: text from the input method, into the source view.
#[cfg(feature = "shot")]
pub(crate) fn script_type(ed: &Entity<Editor>, any: AnyWindowHandle, text: &str, cx: &mut App) -> Option<Result<String, String>> {
    if cx
        .update_window(any, |_, w, cx| ed.read(cx).find_focused_input(w, cx).is_some())
        .unwrap_or(false)
    {
        return None;
    }
    let (is_source, is_split, editable, rich_target, source_entity) = {
        let e = ed.read(cx);
        (
            e.modes.is_source(),
            e.is_split_shown(),
            e.editable,
            e.rich_target(),
            e.modes.source.clone(),
        )
    };
    let src = if is_source {
        source_entity
    } else if is_split {
        let s = source_entity?;
        let src_focused = cx
            .update_window(any, |_, w, cx| s.read(cx).focus.is_focused(w))
            .unwrap_or(false);
        if !editable || src_focused || !rich_target {
            Some(s)
        } else {
            None
        }
    } else {
        None
    }?;
    Some(
        cx.update_window(any, |_, w, cx| src.update(cx, |s, cx| s.replace_text_in_range(None, text, w, cx)))
            .map(|_| String::new())
            .map_err(|e| e.to_string()),
    )
}

#[cfg(all(test, feature = "shot"))]
pub(crate) use tests::{begin_frame_probe, note_painted_frame, take_frame_probe};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "shot")]
    fn leaving_tab_commits_source_preedit_once_before_blur() {
        use gpui::EntityInputHandler;
        let mut cx = gpui::TestAppContext::single();
        let vcx = cx.add_empty_window();
        vcx.update(|window, cx| {
            let ed = crate::editor::state_tests::test_editor("a.md".into(), "body", cx);
            let src = ed.update(cx, |e, cx| {
                e.open_source("body".into(), 0, cx);
                e.modes.source.clone().unwrap()
            });
            src.update(cx, |s, cx| s.replace_and_mark_text_in_range(None, "ni", None, window, cx));
            ed.update(cx, |e, cx| e.leave_tab(window, cx));
            assert!(src.read(cx).marked.is_none());
            assert!(!src.update(cx, |s, cx| s.commit_composition(cx)));
            assert_eq!(ed.read(cx).note_text(), "nibody");
            assert_eq!(ed.read(cx).undo.past.len(), 1);
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn leaving_a_tab_or_going_back_ends_the_scrolling_of_the_source() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let text = "line\n".repeat(50);
            let ed = crate::editor::state_tests::test_editor("a.md".into(), &text, cx);
            let src = ed.update(cx, |e, cx| {
                e.open_source(text.clone(), 0, cx);
                e.modes.source.clone().unwrap()
            });
            let anchor = crate::history::NavAnchor {
                block: 20,
                in_source: true,
                offset_y: 0.0,
                caret_path: None,
                caret_at: 0,
                target_id: None,
            };
            for leaving in [false, true] {
                let s = src.read(cx);
                s.scrollbar.hold_for_test(&s.list, &s.smooth);
                let glide = s.smooth.generation();
                ed.update(cx, |e, cx| {
                    if leaving {
                        e.leave_tab(window, cx);
                    } else {
                        e.restore_nav_anchor(&anchor, window, cx);
                    }
                });
                let s = src.read(cx);
                assert!(!s.scrollbar.is_held(), "leaving: {leaving}");
                assert_ne!(s.smooth.generation(), glide, "leaving: {leaving}");
                assert_eq!(s.top_line(), 20);
            }
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn leaving_the_source_view_ends_its_scrolling() {
        for to in [Mode::Read, Mode::Edit] {
            let mut cx = gpui::TestAppContext::single();
            cx.add_empty_window().update(|window, cx| {
                let text = "line\n".repeat(50);
                let ed = crate::editor::state_tests::test_editor("a.md".into(), &text, cx);
                let src = ed.update(cx, |e, cx| {
                    e.open_source(text.clone(), 0, cx);
                    e.modes.source.clone().unwrap()
                });
                let s = src.read(cx);
                s.scrollbar.hold_for_test(&s.list, &s.smooth);
                let glide = s.smooth.generation();
                ed.update(cx, |e, cx| e.set_mode(to, window, cx));
                assert!(ed.read(cx).modes.mode == to);
                let s = src.read(cx);
                assert!(!s.scrollbar.is_held());
                assert_ne!(s.smooth.generation(), glide);
            });
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn location_timer_drops_with_its_split_mode_or_document() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let ed = crate::editor::state_tests::test_editor("a.md".into(), "body", cx);
            ed.update(cx, |e, cx| {
                let highlight = |e: &mut Editor, cx: &mut Context<Editor>| {
                    let loc = crate::editsplit::PreviewLocation::Text {
                        path: marklore_core::edit::TextPath::top(0),
                        range: 0..2,
                    };
                    e.set_location_highlight(loc, true, cx);
                    assert!(e.locate.is_some());
                };
                e.modes.mode = Mode::Edit;
                e.ensure_split_source("body".into(), 0, cx);
                highlight(e, cx);
                e.apply_document_text("next".into(), false, cx);
                assert!(e.locate.is_none());
                highlight(e, cx);
                e.apply_edit_split_settings(window, cx);
                assert!(e.modes.source.is_none());
                assert!(e.locate.is_none());
                e.ensure_split_source("next".into(), 0, cx);
                highlight(e, cx);
                e.set_mode(Mode::Read, window, cx);
                assert!(e.locate.is_none());
            });
        });
    }

    #[test]
    fn source_synced_clears_the_pending_edit_and_its_start_together() {
        let mut m = ModeState::default();
        m.mark_source_pending();
        m.edits_pending_since = Some(std::time::Instant::now());
        m.set_last_pane(crate::editsplit::ActivePane::Source);
        assert!(m.source_pending());
        m.source_synced(7);
        assert!(!m.source_pending());
        assert_eq!(m.edits_pending_since, None);
        assert_eq!(m.last_synced_doc_rev, 7);
        assert_eq!(m.last_pane(), crate::editsplit::ActivePane::Source);
    }

    #[test]
    fn edit_stays_edit_even_when_rich_blocked() {
        assert_eq!(resolve(Mode::Edit, true), Mode::Edit);
        assert_eq!(resolve(Mode::Edit, false), Mode::Edit);
        assert_eq!(resolve(Mode::Read, false), Mode::Read);
        assert_eq!(resolve(Mode::Source, true), Mode::Source);
        for m in Mode::ALL {
            assert_eq!(Mode::parse(m.name()), Some(m));
        }
        assert_eq!(Mode::parse("preview"), None);
    }

    #[test]
    fn notes_that_round_trip_open_in_read_and_can_be_edited() {
        let text = "# T\r\n\r\nPara *one*.\r\n\r\n- a\r\n- b\r\n";
        let doc = Document::open(text);
        let s = ModeState::opening(&doc, text);
        assert!(s.rich_ok);
        assert!(!s.rich_blocked);
        assert!(s.verbatim.is_none());
        assert_eq!(s.mode, Mode::Read);
        assert_eq!(resolve(Mode::Edit, s.rich_ok), Mode::Edit);
    }

    #[test]
    fn a_note_the_editor_would_rewrite_keeps_its_text_and_splits() {
        // A tree read from one text but standing for another: a note the
        // editor does not write back as it is.
        let text = "# T\n\nbody\n";
        let s = ModeState::opening(&Document::open("# T\n\nother\n"), text);
        assert!(!s.rich_ok);
        assert!(s.rich_blocked);
        assert_eq!(s.verbatim.as_deref(), Some(text));
        assert_eq!(resolve(Mode::Edit, s.rich_ok), Mode::Edit);
        let d = crate::editsplit::decide(Mode::Edit, true, false, s.rich_ok, false);
        assert!(!d.rich_active);
        assert!(d.source_pane_shown);
        assert!(d.blocked_toast);
    }

    #[test]
    fn block_offsets_find_each_block_in_the_text() {
        let text = "---\ntitle: x\n---\n\n# Head\n\nFirst para.\n\n- a\n- b\n\nLast.\n";
        let doc = Document::open(text);
        assert_eq!(doc.save(), text);
        for (b, needle) in [(1, "# Head"), (2, "First"), (3, "- a"), (4, "Last")] {
            assert_eq!(block_offset(&doc, text.len(), b), text.find(needle).unwrap(), "block {b}");
            assert_eq!(block_at_offset(&doc, text.len(), text.find(needle).unwrap() + 1), b);
        }
        assert_eq!(block_offset(&doc, text.len(), 0), 0);
        assert_eq!(block_at_offset(&doc, text.len(), 0), 0);
    }

    #[test]
    fn fresh_preview_press_keeps_arrival_rev_across_own_popover_commit() {
        let mut modes = ModeState::default();
        // Paint is current (rev 5) when the press arrives outside the popover.
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 1, true),
            Some(5)
        );
        // Capture commits the display formula popover, advancing doc_rev to 6.
        let doc = Document::open("$$\nx^2+1\n$$\n\ntarget paragraph\n");
        let press_rev = modes.preview_press_rev(6);
        assert!(!PaintRev::at(5).is_stale(modes.source_pending, press_rev));
        assert!(!PaintRev::at(5).hit_is_stale(modes.source_pending, press_rev, 5));
        let target = crate::editor::sanitize_caret(
            &doc,
            marklore_core::edit::Caret {
                path: marklore_core::edit::TextPath::top(1),
                at: 2,
            },
        );
        assert_eq!(target.path, marklore_core::edit::TextPath::top(1));
        assert_eq!(target.at, 2);

        // Once the press ends, paint rev 5 against doc_rev 6 is stale again.
        modes.end_preview_press();
        assert!(PaintRev::at(5).hit_is_stale(modes.source_pending, modes.preview_press_rev(6), 5));

        // A press arriving on already-stale paint stays dropped.
        assert_eq!(
            modes.begin_preview_press(4, 5, MouseButton::Left, 1, true),
            None
        );
        assert!(PaintRev::at(4).hit_is_stale(modes.source_pending, modes.preview_press_rev(5), 4));
        modes.source_pending = true;
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 1, true),
            None
        );
    }

    #[test]
    fn dropped_stale_press_resets_next_accepted_click_count() {
        let mut modes = ModeState::default();
        // Press 1 arrives on stale paint and is dropped.
        assert_eq!(
            modes.begin_preview_press(4, 5, MouseButton::Left, 1, true),
            None
        );
        assert_eq!(modes.last_preview_click_count, 0);

        // Paint refreshes; Windows sends click_count=2 for the retry, which rebases to 1 (Ctrl-click navigates).
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 2, true),
            Some(5)
        );
        assert_eq!(modes.preview_click_count(MouseButton::Left, 2), 1);
        assert_eq!(modes.last_preview_click_count, 1);

        // Immediate follow-up press with raw count 3 is count 2 (double-click).
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 3, true),
            Some(5)
        );
        assert_eq!(modes.preview_click_count(MouseButton::Left, 3), 2);
        assert_eq!(modes.last_preview_click_count, 2);

        // A fresh OS click sequence (raw count 1) clears the drop offset.
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 1, true),
            Some(5)
        );
        assert_eq!(modes.preview_click_count(MouseButton::Left, 1), 1);
        assert_eq!(
            modes.begin_preview_press(5, 5, MouseButton::Left, 2, true),
            Some(5)
        );
        assert_eq!(modes.preview_click_count(MouseButton::Left, 2), 2);

        // Two consecutive dropped stale presses (1, 2) rebase retry 3 to 1.
        assert_eq!(
            modes.begin_preview_press(5, 6, MouseButton::Left, 1, true),
            None
        );
        assert_eq!(
            modes.begin_preview_press(5, 6, MouseButton::Left, 2, true),
            None
        );
        assert_eq!(
            modes.begin_preview_press(6, 6, MouseButton::Left, 3, true),
            Some(6)
        );
        assert_eq!(modes.preview_click_count(MouseButton::Left, 3), 1);
    }

    #[test]
    fn own_commit_keeps_arrival_rev_for_caret_placement_only() {
        use crate::editor::caret_path_kept;
        use marklore_core::edit::{Step, TextPath};
        let lists = "- [ ] first task\n\n1. [ ] second task\n";
        let edited = Document::open(&format!("$$\nx^2+1\n$$\n\n{lists}"));
        // Clearing the formula in its popover deletes it: both lists move up.
        let mut cleared = Document::open(lists);
        let item = TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None };
        let mut modes = ModeState::default();
        // Outside a press nothing is recorded.
        modes.note_press_change(0..3);
        assert_eq!(modes.press_change, None);
        assert_eq!(modes.begin_preview_press(5, 5, MouseButton::Left, 1, true), Some(5));
        let arrival = modes.preview_press_rev(6);
        // Capture committed (doc_rev 6): controls that change the document check the live revision.
        assert!(PaintRev::at(5).hit_is_stale(false, 6, 5));
        // A caret hit may use the arrival revision only while the path holds the painted text.
        assert!(!PaintRev::at(5).hit_is_stale(false, arrival, 5));
        assert!(!caret_path_kept(&cleared, own_change(0..3).as_ref(), &item, "first task"));
        assert!(caret_path_kept(&edited, own_change(0..0).as_ref(), &item, "first task"));
        // No change recorded by the press: dropped.
        assert!(!caret_path_kept(&edited, None, &item, "first task"));
        // A second click on the fresh paint toggles the task it shows.
        modes.end_preview_press();
        assert_eq!(modes.begin_preview_press(6, 6, MouseButton::Left, 1, true), Some(6));
        assert!(!PaintRev::at(6).hit_is_stale(false, modes.preview_press_rev(6), 6));
        assert!(cleared.toggle_task(&TextPath::top(0), 0));
        assert_eq!(cleared.save(), "- [x] first task\n\n1. [ ] second task\n");
    }

    /// What a fresh press records when its own capture changes the note.
    fn own_change(paths: Range<usize>) -> Option<Range<usize>> {
        let mut modes = ModeState::default();
        assert_eq!(modes.begin_preview_press(5, 5, MouseButton::Left, 1, true), Some(5));
        modes.note_press_change(paths);
        modes.press_change
    }

    #[test]
    fn caret_hit_above_a_deleted_formula_is_kept() {
        use crate::editor::caret_path_kept;
        use marklore_core::edit::TextPath;
        // Clearing the formula at block 2 removes it.
        let after = Document::open("one\n\ntwo\n");
        let change = own_change(2..3);
        assert!(caret_path_kept(&after, change.as_ref(), &TextPath::top(0), "one"));
        assert!(caret_path_kept(&after, change.as_ref(), &TextPath::top(1), "two"));
    }

    #[test]
    fn caret_hit_the_deletion_shifts_is_dropped() {
        use crate::editor::caret_path_kept;
        use marklore_core::edit::TextPath;
        // The formula at block 1 goes: the paragraph below moves up into the painted path, with the same text.
        let after = Document::open("one\n\nRepeat\n\nRepeat\n");
        let change = own_change(1..4);
        assert!(!caret_path_kept(&after, change.as_ref(), &TextPath::top(2), "Repeat"));
        assert!(!caret_path_kept(&after, change.as_ref(), &TextPath::top(1), "Repeat"));
        // A formula edited in place moves nothing.
        assert!(caret_path_kept(&after, own_change(1..1).as_ref(), &TextPath::top(2), "Repeat"));
    }

    #[test]
    fn caret_hit_below_a_rolled_back_split_is_dropped() {
        use crate::editor::caret_path_kept;
        use marklore_core::edit::TextPath;
        // `$$` typed at the end of `Start` split it; the press rolls the empty formula back
        // (the undo history still holds the four blocks of a formula committed earlier).
        let made = Document::open("Start\n\n**Repeat**\n\n*Repeat*\n");
        let split = Document::open("Start\n\n$$\n$$\n\n**Repeat**\n\n*Repeat*\n");
        let change = own_change(crate::mathpop::rollback_press_paths(&split.blocks, &made.blocks, 1));
        // The bold paragraph was painted at block 2; the italic one is there now.
        assert!(!caret_path_kept(&made, change.as_ref(), &TextPath::top(2), "Repeat"));
        assert!(caret_path_kept(&made, change.as_ref(), &TextPath::top(0), "Start"));
    }

    #[test]
    fn nested_formula_deletion_keeps_hits_outside_its_quote() {
        use crate::{editor::caret_path_kept, mathpop::math_press_paths};
        use marklore_core::edit::{Step, TextPath};
        let formula = TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None };
        let hit = TextPath { steps: vec![Step::Quote(1)], ..formula.clone() };
        let mut doc = Document::open("> $$x$$\n>\n> **Repeat**\n>\n> *Repeat*\n\nOutside\n");
        let painted = doc.flat(&hit).unwrap().text;
        let old_len = doc.blocks.len();
        assert!(doc.remove_math_display(&formula));
        assert_eq!(doc.flat(&hit).unwrap().text, painted);
        let change = own_change(math_press_paths(formula.block, old_len, doc.blocks.len()));
        assert!(!caret_path_kept(&doc, change.as_ref(), &hit, &painted));
        assert!(caret_path_kept(&doc, change.as_ref(), &TextPath::top(1), "Outside"));

        // Removing the quote's only child also removes the top-level quote.
        let mut doc = Document::open("> $$x$$\n\n**Repeat**\n\n*Repeat*\n");
        let old_len = doc.blocks.len();
        assert!(doc.remove_math_display(&formula));
        let change = own_change(math_press_paths(formula.block, old_len, doc.blocks.len()));
        assert!(!caret_path_kept(&doc, change.as_ref(), &TextPath::top(1), "Repeat"));
    }

    #[test]
    fn nested_split_rollback_keeps_hits_outside_its_quote() {
        use crate::{editor::caret_path_kept, mathpop::rollback_press_paths};
        use marklore_core::{edit::{Caret, Step, TextPath}, rules::insert_inline_formula};
        let source = "> Start\n>\n> **Repeat**\n>\n> *Repeat*\n\nOutside\n";
        let made = Document::open(source);
        let mut split = Document::open(source);
        let caret = Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }, at: 5 };
        let inline = insert_inline_formula(&mut split, &caret, &caret).unwrap();
        let display = split.split_inline_atom_to_math_display(&inline.path, inline.at).unwrap();
        let hit = TextPath { steps: vec![Step::Quote(2)], ..inline.path };
        let painted = split.flat(&hit).unwrap().text;
        assert_eq!(made.flat(&hit).unwrap().text, painted);
        let change = own_change(rollback_press_paths(&split.blocks, &made.blocks, display.block));
        assert!(!caret_path_kept(&made, change.as_ref(), &hit, &painted));
        assert!(caret_path_kept(&made, change.as_ref(), &TextPath::top(1), "Outside"));
    }

    #[test]
    fn caret_hit_above_a_rolled_back_split_is_kept() {
        use crate::editor::caret_path_kept;
        use marklore_core::edit::TextPath;
        // No undo history: `$$` at the end of the second paragraph, then a click on the first.
        let made = Document::open("first\n\nsecond\n");
        let split = Document::open("first\n\nsecond\n\n$$\n$$\n");
        let change = own_change(crate::mathpop::rollback_press_paths(&split.blocks, &made.blocks, 2));
        assert!(caret_path_kept(&made, change.as_ref(), &TextPath::top(0), "first"));
    }

    #[test]
    fn clearing_fresh_inline_formula_invalidates_paint_without_undo() {
        use crate::{editor::caret_path_kept, mathpop::math_pop_changes};
        use marklore_core::{edit::{ATOM, Caret, TextPath}, rules::insert_inline_formula};
        let before = Document::open("abc def ghi\n");
        let mut doc = Document::open("abc def ghi\n");
        let caret = Caret { path: TextPath::top(0), at: 0 };
        let inline = insert_inline_formula(&mut doc, &caret, &caret).unwrap();
        let painted = doc.flat(&inline.path).unwrap().text;
        assert_eq!(painted, format!("{ATOM}abc def ghi"));
        let removed = doc.set_formula(&inline.path, inline.at, "");
        assert_eq!(removed, Some(0));
        assert_eq!(math_pop_changes(&before.blocks, &doc.blocks, removed.is_some()), (false, true));
        assert!(!caret_path_kept(&doc, own_change(0..0).as_ref(), &inline.path, &painted));
    }

    #[test]
    fn dropped_caret_press_then_click_on_fresh_paint_is_single() {
        let mut modes = ModeState::default();
        // Fresh paint when the press arrives; its own commit then drops the caret hit.
        assert_eq!(modes.begin_preview_press(5, 5, MouseButton::Left, 1, true), Some(5));
        modes.note_dropped_preview_press(MouseButton::Left, 1);
        modes.end_preview_press();
        assert_eq!(modes.begin_preview_press(6, 6, MouseButton::Left, 2, true), Some(6));
        assert_eq!(modes.preview_click_count(MouseButton::Left, 2), 1);
        assert_eq!(modes.last_preview_click_count, 1);
    }

    #[test]
    fn visible_modes_respect_source_button_setting_and_special_views() {
        let normal_off: Vec<Mode> = visible_modes_for(false, false, false).collect();
        assert_eq!(normal_off, vec![Mode::Read, Mode::Edit]);
        assert_eq!(normal_off.iter().position(|&m| m == Mode::Source), None);

        let normal_on: Vec<Mode> = visible_modes_for(false, false, true).collect();
        assert_eq!(normal_on, vec![Mode::Read, Mode::Edit, Mode::Source]);
        assert_eq!(normal_on.iter().position(|&m| m == Mode::Source), Some(2));

        let generated_off: Vec<Mode> = visible_modes_for(false, true, false).collect();
        assert_eq!(generated_off, vec![Mode::Read, Mode::Edit]);
        let generated_on: Vec<Mode> = visible_modes_for(false, true, true).collect();
        assert_eq!(generated_on, vec![Mode::Read, Mode::Edit]);

        let diff_off: Vec<Mode> = visible_modes_for(true, false, false).collect();
        assert_eq!(diff_off, vec![Mode::Read, Mode::Source]);
        let diff_on: Vec<Mode> = visible_modes_for(true, false, true).collect();
        assert_eq!(diff_on, vec![Mode::Read, Mode::Source]);
    }

    #[test]
    fn toggle_task_updates_single_block_and_keeps_crlf_byte_exact() {
        let src = "Intro\r\n\r\n- [ ] first\r\n  * [x] nested\r\n+ [X] third\r\n\r\nEnd\r\n";
        let mut doc = Document::open(src);
        assert!(doc.toggle_task(&marklore_core::edit::TextPath::top(1), 0));
        assert_eq!(doc.save(), "Intro\r\n\r\n- [x] first\r\n  * [x] nested\r\n+ [X] third\r\n\r\nEnd\r\n");
        let nested = marklore_core::edit::TextPath {
            block: 1,
            steps: vec![marklore_core::edit::Step::List(0, 1)],
            cell: None,
        };
        assert!(doc.toggle_task(&nested, 0));
        assert_eq!(doc.save(), "Intro\r\n\r\n- [x] first\r\n  * [ ] nested\r\n+ [X] third\r\n\r\nEnd\r\n");
    }

    #[test]
    fn verbatim_task_toggle_patches_only_the_toggled_checkbox_and_guards_readonly() {
        let src = "Before\r\n\r\n- [ ] alpha\r\n- [x] beta\r\n\r\n<span>keep</span>\r\n";
        let mut doc = Document::open(src);
        let origin = doc.blocks[1].origin.expect("origin");
        let range = verbatim_slot_span(&doc, src, origin).expect("slot span");
        let orig = doc.blocks[1].block.clone();
        assert!(doc.toggle_task(&marklore_core::edit::TextPath::top(1), 0));
        let patched = patch_verbatim_task_toggle(src, range, &orig, &doc.blocks[1].block, doc.ref_defs_arc())
            .expect("patched text");
        assert_eq!(patched, "Before\r\n\r\n- [x] alpha\r\n- [x] beta\r\n\r\n<span>keep</span>\r\n");
        assert!(can_toggle_task_for(false, false, false, false));
        assert!(!can_toggle_task_for(true, false, false, false));
        assert!(!can_toggle_task_for(false, true, false, false));
        assert!(!can_toggle_task_for(false, false, true, false));
        assert!(!can_toggle_task_for(false, false, false, true));
    }

    #[test]
    fn verbatim_task_toggle_keeps_ref_links_gap_and_raw_html_byte_exact() {
        let src = "- [ ] see [x][ref]\n\nParagraph\n\n[ref]: https://example.com\n\n<div>raw</div>\n";
        let mut doc = Document::open(src);
        let origin = doc.blocks[0].origin.expect("origin");
        let range = verbatim_slot_span(&doc, src, origin).expect("slot span");
        let orig = doc.blocks[0].block.clone();
        assert!(doc.toggle_task(&marklore_core::edit::TextPath::top(0), 0));
        let patched = patch_verbatim_task_toggle(src, range.clone(), &orig, &doc.blocks[0].block, doc.ref_defs_arc())
            .expect("patched text");
        assert_eq!(
            patched,
            "- [x] see [x][ref]\n\nParagraph\n\n[ref]: https://example.com\n\n<div>raw</div>\n"
        );
        // Toggling back restores every byte.
        let toggled_orig = doc.blocks[0].block.clone();
        assert!(doc.toggle_task(&marklore_core::edit::TextPath::top(0), 0));
        let restored = patch_verbatim_task_toggle(&patched, range, &toggled_orig, &doc.blocks[0].block, doc.ref_defs_arc())
            .expect("restored text");
        assert_eq!(restored, src);
    }

    #[test]
    fn verbatim_slot_span_rejects_multi_block_slot() {
        let src = "para\n# heading\n\n<span>raw</span>\n";
        let doc = Document::open(src);
        let multi = doc.slots().iter().position(|s| s.text.is_none());
        if let Some(ix) = multi {
            assert_eq!(verbatim_slot_span(&doc, src, ix), None);
        }
        assert_eq!(verbatim_slot_span(&doc, src, doc.slots().len()), None);
        assert_eq!(verbatim_slot_span(&doc, "short", 0), None);
    }

    #[test]
    fn save_failed_flag_is_typed_and_language_independent() {
        let mut state = ModeState::default();
        assert!(!state.save_failed);
        state.save_failed = true;
        assert!(state.save_failed);
        state.save_failed = false;
        assert!(!state.save_failed);
    }

    #[cfg(feature = "shot")]
    fn modepin_style() -> crate::textblock::TextStyle {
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
    fn modepin_list_note() -> String {
        let mut out = String::new();
        for i in 0..=20 {
            out.push_str(&format!(
                "- Entry {i:02}: alpha<br>beta<br>gamma [^fn1] extra words to wrap in narrow split view\n"
            ));
        }
        for i in 21..80 {
            out.push_str(&format!("- Entry {i:02}: plain `code_{i:02}`\n"));
        }
        out.push_str("\n[^fn1]: Footnote definition body for mode switch test.\n");
        out
    }

    /// Draws frames until the reading pin of a mode switch has settled (at most 8).
    #[cfg(feature = "shot")]
    fn settle_mode_pin(vcx: &mut gpui::VisualTestContext, ed: &Entity<Editor>) {
        vcx.run_until_parked();
        for _ in 0..8 {
            if !vcx.update(|_, cx| ed.read(cx).has_pending_pin()) {
                return;
            }
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
    }

    #[cfg(feature = "shot")]
    fn scroll_path_near_top(
        vcx: &mut gpui::VisualTestContext,
        ed: &Entity<Editor>,
        path: &marklore_core::edit::TextPath,
        top_margin: gpui::Pixels,
    ) {
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: path.block, offset_in_item: px(1100.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        for _ in 0..8 {
            let found = vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    let eff_top = e.effective_drag_viewport().top();
                    let Some((b, _)) = e.painted.get(path) else {
                        e.list.scroll_by(px(320.0));
                        cx.notify();
                        return false;
                    };
                    let dy = b.top() - (eff_top + top_margin);
                    if f32::from(dy).abs() > 0.5 {
                        e.list.scroll_by(dy);
                        cx.notify();
                    }
                    true
                })
            });
            vcx.run_until_parked();
            if found {
                break;
            }
        }
    }

    /// Undo and redo of an edit made in the source, above the view, below it and
    /// in the block at its top, leave that block at the top of the page.
    #[test]
    #[cfg(feature = "shot")]
    fn undoing_a_source_edit_keeps_the_place_on_the_page() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::TextPath;

        let text: String = (0..200).map(|i| format!("Paragraph {i} here\n\n")).collect();
        for (at, typed) in [(0, "one\n\ntwo\n\n"), (150, "one\n\ntwo\n\n"), (100, "one ")] {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let (ed, vcx) = cx.add_window_view(|_, cx| {
                Editor::from_text("Note.md".into(), text.clone(), None, modepin_style(), "test", 18, Default::default(), cx)
            });
            vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
            vcx.run_until_parked();
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            vcx.update(|w, cx| {
                src.update(cx, |s, cx| {
                    s.go(text.find(&format!("Paragraph {at} ")).unwrap(), false, cx);
                    s.replace_text_in_range(None, typed, w, cx);
                })
            });
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
            settle_mode_pin(vcx, &ed);
            let edited = ed.read_with(vcx, |e, _| e.note_text());
            assert_ne!(edited, text);

            let here = ed.read_with(vcx, |e, _| {
                (0..e.doc.blocks.len())
                    .find(|&b| e.doc.flat(&TextPath::top(b)).unwrap().text.ends_with("Paragraph 100 here"))
                    .unwrap()
            });
            ed.update(vcx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: here, offset_in_item: px(7.0) });
                cx.notify();
            });
            vcx.run_until_parked();
            for redo in [false, true] {
                vcx.update(|w, cx| {
                    ed.update(cx, |e, cx| {
                        if redo {
                            e.redo(&crate::editor::Redo, w, cx);
                        } else {
                            e.undo(&crate::editor::Undo, w, cx);
                        }
                    })
                });
                vcx.run_until_parked();
                ed.read_with(vcx, |e, _| {
                    assert_eq!(e.note_text(), if redo { edited.as_str() } else { text.as_str() });
                    let top = e.list.logical_scroll_top();
                    let shown = e.doc.flat(&TextPath::top(top.item_ix)).unwrap().text;
                    assert!(shown.ends_with("Paragraph 100 here"), "{at} {redo}: {shown}");
                    assert_eq!(top.offset_in_item, px(7.0), "{at} {redo}");
                });
            }
        }
    }

    /// Editing to source and back takes the caret and the selection along, also
    /// out of sight, and leaves the page where it was; back without a move in the
    /// source the editing view's own stay.
    #[test]
    #[cfg(feature = "shot")]
    fn switching_between_editing_and_source_takes_the_selection_along_and_keeps_the_page() {
        use marklore_core::edit::{Caret, TextPath};

        let text: String = (0..200).map(|i| format!("Paragraph {i} here\n\n")).collect();
        let at = |i: usize| text.find(&format!("Paragraph {i} here")).unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), text.clone(), None, modepin_style(), "test", 18, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        settle_mode_pin(vcx, &ed);
        ed.read_with(vcx, |e, _| {
            for i in [40, 120, 150] {
                assert_eq!(e.doc.flat(&TextPath::top(i)).unwrap().text, format!("Paragraph {i} here"));
            }
        });
        // "here" in paragraph 150, far below the page's top at paragraph 40.
        let (anchor, head) = (Caret { path: TextPath::top(150), at: 13 }, Caret { path: TextPath::top(150), at: 17 });
        ed.update(vcx, |e, cx| {
            e.list.scroll_to(ListOffset { item_ix: 40, offset_in_item: px(0.0) });
            e.move_to_opts(anchor.clone(), false, false, false, cx);
            e.move_to_opts(head.clone(), false, true, false, cx);
            cx.notify();
        });
        settle_mode_pin(vcx, &ed);
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
        settle_mode_pin(vcx, &ed);
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        src.read_with(vcx, |s, _| {
            assert_eq!((s.buf.anchor, s.buf.head), (at(150) + 13, at(150) + 17));
            assert_eq!(s.top_offset(), at(40), "the page stays where the editing view showed it");
        });
        // Back with nothing moved: caret, selection and page as they were.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        settle_mode_pin(vcx, &ed);
        ed.read_with(vcx, |e, _| {
            assert_eq!((e.anchor.clone(), e.caret.clone()), (Some(anchor.clone()), head.clone()));
            assert_eq!(e.list.logical_scroll_top().item_ix, 40);
        });
        // A selection made in the source comes back: "12" of paragraph 120.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
        settle_mode_pin(vcx, &ed);
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        src.update(vcx, |s, cx| {
            s.go(at(120) + 10, false, cx);
            s.go(at(120) + 12, true, cx);
        });
        settle_mode_pin(vcx, &ed);
        let byte = src.read_with(vcx, |s, _| s.top_offset());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        settle_mode_pin(vcx, &ed);
        ed.read_with(vcx, |e, _| {
            let path = TextPath::top(120);
            assert_eq!((e.anchor.clone(), e.caret.clone()), (Some(Caret { path: path.clone(), at: 10 }), Caret { path, at: 12 }));
            assert_eq!(e.list.logical_scroll_top().item_ix, e.block_for_source_offset(byte, text.len()));
        });
    }

    /// Two fences in a row go to the source and back as written, as two rules;
    /// a property typed between them there makes them front matter.
    #[test]
    #[cfg(feature = "shot")]
    fn two_fences_in_a_row_are_rules_on_the_way_through_the_source() {
        use gpui::EntityInputHandler as _;

        let text = "---\n---\n\nBody.\n";
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), text.into(), None, modepin_style(), "test", 18, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        settle_mode_pin(vcx, &ed);
        for typed in ["", "a: 1\n"] {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
            settle_mode_pin(vcx, &ed);
            let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
            vcx.update(|w, cx| {
                src.update(cx, |s, cx| {
                    assert_eq!(s.text(), text);
                    s.go("---\n".len(), false, cx);
                    if !typed.is_empty() {
                        s.replace_text_in_range(None, typed, w, cx);
                    }
                })
            });
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
            settle_mode_pin(vcx, &ed);
            ed.read_with(vcx, |e, _| {
                assert_eq!(e.note_text(), format!("---\n{typed}---\n\nBody.\n"));
                assert_eq!(e.doc.has_frontmatter(), !typed.is_empty());
                assert_eq!(e.doc.blocks.len(), if typed.is_empty() { 3 } else { 2 });
            });
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn switching_to_source_from_an_empty_item_puts_the_caret_after_its_own_mark() {
        use marklore_core::edit::{Caret, Step, TextPath};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), "- a\n- \n".into(), None, modepin_style(), "test", 18, Default::default(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx)));
        settle_mode_pin(vcx, &ed);
        let path = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
        ed.update(vcx, |e, cx| e.move_to_opts(Caret { path, at: 0 }, false, false, false, cx));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(Mode::Source, w, cx)));
        settle_mode_pin(vcx, &ed);
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        src.read_with(vcx, |s, _| assert_eq!((s.buf.anchor, s.buf.head), (6, 6)));
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_keeps_reading_line_in_long_list() {
        use gpui::size;
        use marklore_core::edit::{Step, TextPath};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = modepin_list_note();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("Note.md"),
                text,
                None,
                modepin_style(),
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let p50 = TextPath { block: 0, steps: vec![Step::List(50, 0)], cell: None };
        scroll_path_near_top(vcx, &ed, &p50, px(12.0));

        let (y0, caret0, sel0) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let eff = e.effective_drag_viewport();
            let b = e.painted.get(&p50).expect("entry 50 painted in Edit").0;
            assert!(
                b.top() >= eff.top() - px(4.0) && b.top() < eff.top() + px(40.0),
                "entry 50 should sit near viewport top: top={:?}, eff={:?}",
                b.top(),
                eff.top()
            );
            assert_eq!(e.list.logical_scroll_top().item_ix, 0);
            assert!(e.list.logical_scroll_top().offset_in_item > px(800.0));
            (b.top(), e.caret.clone(), e.sel())
        });

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let y_read = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.mode, Mode::Read);
            assert!(!e.has_pending_pin());
            assert_eq!(e.caret, caret0);
            assert_eq!(e.sel(), sel0);
            e.painted.get(&p50).expect("entry 50 painted in Read").0.top()
        });
        assert!(
            f32::from(y_read - y0).abs() <= 1.0,
            "Edit -> Read jumped reading line: y0={y0:?} y_read={y_read:?}"
        );

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let y_edit = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.mode, Mode::Edit);
            assert!(!e.has_pending_pin());
            assert_eq!(e.caret, caret0);
            assert_eq!(e.sel(), sel0);
            e.painted.get(&p50).expect("entry 50 painted back in Edit").0.top()
        });
        assert!(
            f32::from(y_edit - y0).abs() <= 1.0,
            "Read -> Edit jumped reading line: y0={y0:?} y_edit={y_edit:?}"
        );
    }

    #[cfg(feature = "shot")]
    struct SplitHost(Entity<Editor>);

    #[cfg(feature = "shot")]
    impl gpui::Render for SplitHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let split = self.0.read(cx).is_split_shown();
            let mut row = div().size_full().flex().flex_row();
            if split {
                row = row.child(div().w(px(500.0)).h_full().flex_none());
            }
            row.child(div().flex_1().min_w_0().h_full().child(self.0.clone()))
        }
    }

    #[cfg(feature = "shot")]
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct PaintedFrame {
        pub(crate) scroll_top: gpui::ListOffset,
        pub(crate) step_px: Option<f32>,
        pub(crate) target_top: Option<gpui::Pixels>,
        pub(crate) animating: bool,
        pub(crate) outline_pending: bool,
    }

    #[cfg(feature = "shot")]
    struct ModePinFrameProbe {
        editor: gpui::EntityId,
        path: marklore_core::edit::TextPath,
        last_top: Option<(gpui::ListOffset, u64)>,
        frames: Vec<PaintedFrame>,
    }

    #[cfg(feature = "shot")]
    thread_local! {
        static MODE_PIN_PROBE: RefCell<Option<ModePinFrameProbe>> = const { RefCell::new(None) };
    }

    #[cfg(feature = "shot")]
    pub(crate) struct FrameProbeGuard;

    #[cfg(feature = "shot")]
    impl Drop for FrameProbeGuard {
        fn drop(&mut self) {
            MODE_PIN_PROBE.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn begin_frame_probe(
        editor: gpui::EntityId,
        path: marklore_core::edit::TextPath,
        initial_top: Option<(gpui::ListOffset, u64)>,
    ) -> FrameProbeGuard {
        MODE_PIN_PROBE.with(|slot| {
            *slot.borrow_mut() = Some(ModePinFrameProbe {
                editor,
                path,
                last_top: initial_top,
                frames: Vec::new(),
            });
        });
        FrameProbeGuard
    }

    #[cfg(feature = "shot")]
    pub(crate) fn take_frame_probe() -> Vec<PaintedFrame> {
        MODE_PIN_PROBE
            .with(|slot| slot.borrow_mut().take().map(|p| p.frames).unwrap_or_default())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn note_painted_frame(editor: gpui::EntityId, ed: &Editor) {
        MODE_PIN_PROBE.with(|slot| {
            if let Some(probe) = &mut *slot.borrow_mut()
                && probe.editor == editor
            {
                let (prev_top, prev_gen) = probe
                    .last_top
                    .unwrap_or((gpui::ListOffset::default(), u64::MAX));
                let (delta, scroll_top, cur_gen) =
                    ed.list.scroll_delta_from_untracked(prev_top, prev_gen);
                probe.last_top = Some((scroll_top, cur_gen));
                probe.frames.push(PaintedFrame {
                    scroll_top,
                    step_px: delta.map(f32::from),
                    target_top: ed.painted.get(&probe.path).map(|(b, _)| b.top()),
                    animating: ed.smooth_scroll.is_animating(),
                    outline_pending: ed.has_outline_target(),
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    fn switch_and_check_every_frame(
        vcx: &mut gpui::VisualTestContext,
        ed: &Entity<Editor>,
        to: Mode,
        path: &marklore_core::edit::TextPath,
        y0: gpui::Pixels,
        label: &str,
    ) {
        let _guard = begin_frame_probe(ed.entity_id(), path.clone(), None);

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(to, w, cx));
        });
        vcx.run_until_parked();
        for _ in 0..4 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }

        let frames: Vec<Option<gpui::Pixels>> =
            take_frame_probe().into_iter().map(|f| f.target_top).collect();
        assert!(
            frames.len() >= 5,
            "{label}: expected at least 5 frames, got {}",
            frames.len()
        );
        let first = frames[0].unwrap_or_else(|| {
            panic!("{label}: reading line {path:?} was not painted on frame 0 (frames={frames:?})")
        });
        assert!(
            f32::from(first - y0).abs() <= 1.0,
            "{label}: first frame jumped reading line: y0={y0:?} frame0={first:?} frames={frames:?}"
        );
        for (ix, top_opt) in frames.iter().enumerate().skip(1) {
            let y = top_opt.unwrap_or_else(|| {
                panic!("{label}: reading line {path:?} missing on frame {ix} (frames={frames:?})")
            });
            assert!(
                f32::from(y - y0).abs() <= 1.0 && f32::from(y - first).abs() <= 0.5,
                "{label}: frame {ix} moved reading line: y0={y0:?} frame0={first:?} frame{ix}={y:?} frames={frames:?}"
            );
        }
        assert!(
            !vcx.update(|_, cx| ed.read(cx).has_pending_pin()),
            "{label}: pending pin still active after settling"
        );
    }

    #[cfg(feature = "shot")]
    fn modepin_mixed_note() -> String {
        let mut out = String::from("# Mixed Note Title\n\n");
        for i in 0..12 {
            out.push_str(&format!(
                "Intro {i:02}: alpha<br>beta<br>gamma [^fn1] extra words across the column.\n\n"
            ));
        }
        out.push_str("```rust\nfn helper(x: usize) -> usize {\n    x + 1\n}\n```\n\n");
        out.push_str(
            "| Col A | Col B | Col C |\n| --- | --- | --- |\n| one | two | three |\n| four | five | six |\n\n",
        );
        out.push_str("## Mid Section\n\n");
        out.push_str(
            "Buffer line 1<br>Buffer line 2<br>Buffer line 3<br>Buffer line 4<br>Buffer line 5 [^fn1] with enough text to wrap cleanly.\n\n",
        );
        out.push_str("## Target reading heading\n\n");
        for i in 0..12 {
            out.push_str(&format!(
                "Trailing {i:02}: keeping enough height below the reading line so the scroll position never clamps at the bottom.\n\n"
            ));
        }
        out.push_str("[^fn1]: Footnote definition body for mixed block mode switch test.\n");
        out
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_keeps_reading_line_with_split_source_pane() {
        use gpui::size;
        use marklore_core::edit::{Step, TextPath};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = modepin_list_note();
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = cx.new(|cx| {
                Editor::from_text(
                    PathBuf::from("Note.md"),
                    text,
                    None,
                    modepin_style(),
                    "test",
                    18,
                    PathBuf::new(),
                    cx,
                )
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            SplitHost(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.modes.rich_ok = false;
                e.modes.rich_blocked = true;
                e.set_mode(Mode::Edit, w, cx);
            });
        });
        vcx.run_until_parked();

        let p50 = TextPath { block: 0, steps: vec![Step::List(50, 0)], cell: None };
        scroll_path_near_top(vcx, &ed, &p50, px(12.0));

        let (y0, edit_w) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.is_split_shown());
            let w = e.list.viewport_bounds().size.width;
            assert!(w < px(600.0), "split preview should be narrowed: {w:?}");
            let b = e.painted.get(&p50).expect("entry 50 painted in split Edit").0;
            (b.top(), w)
        });

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let (y_read, read_w) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.mode, Mode::Read);
            assert!(!e.is_split_shown());
            assert!(!e.has_pending_pin());
            (
                e.painted.get(&p50).expect("entry 50 painted in Read").0.top(),
                e.list.viewport_bounds().size.width,
            )
        });
        assert!(
            read_w > edit_w + px(200.0),
            "Read mode should widen preview: edit_w={edit_w:?} read_w={read_w:?}"
        );
        assert!(
            f32::from(y_read - y0).abs() <= 1.0,
            "Split Edit -> Read jumped reading line: y0={y0:?} y_read={y_read:?}"
        );

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let (y_edit, edit_w2) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.mode, Mode::Edit);
            assert!(e.is_split_shown());
            assert!(!e.has_pending_pin());
            (
                e.painted.get(&p50).expect("entry 50 painted back in split Edit").0.top(),
                e.list.viewport_bounds().size.width,
            )
        });
        assert!(edit_w2 < px(600.0));
        assert!(
            f32::from(y_edit - y0).abs() <= 1.0,
            "Read -> Split Edit jumped reading line: y0={y0:?} y_edit={y_edit:?}"
        );
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_keeps_line_inside_tall_paragraph_and_clears_pin_on_scroll() {
        use gpui::{point, size};
        use marklore_core::edit::TextPath;
        use std::path::PathBuf;

        let mut text = String::new();
        for i in 0..15 {
            text.push_str(&format!("- Entry {i:02}: alpha<br>beta<br>gamma [^fn1]\n"));
        }
        text.push('\n');
        for i in 0..8 {
            text.push_str(&format!(
                "Lead {i:02} alpha<br>beta<br>gamma [^fn1] inside the top of the tall paragraph. "
            ));
        }
        for i in 0..40 {
            text.push_str(&format!(
                "Sentence {i:02} inside the tall paragraph wraps across many lines in the column so the viewport top sits well below its first line. "
            ));
        }
        text.push_str("\n\n");
        for i in 0..20 {
            text.push_str(&format!(
                "Trailing paragraph {i:02} keeping enough room below the tall paragraph.\n\n"
            ));
        }
        text.push_str("[^fn1]: Footnote definition for tall paragraph test.\n");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("Note.md"),
                text,
                None,
                modepin_style(),
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let p_tall = TextPath::top(1);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: 1, offset_in_item: px(0.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let eff_top = e.effective_drag_viewport().top();
                let b = e.painted.get(&p_tall).expect("tall paragraph painted").0;
                e.list.scroll_by(b.top() - eff_top + px(350.0));
                cx.notify();
            });
        });
        vcx.run_until_parked();

        let (char_at, up, y0) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let eff = e.effective_drag_viewport();
            let (b, lay) = e.painted.get(&p_tall).expect("tall paragraph painted after scroll");
            assert!(b.top() < eff.top() - px(100.0), "top should sit above viewport: {:?}", b.top());
            assert!(b.bottom() > eff.top() + px(100.0), "bottom should sit below viewport top: {:?}", b.bottom());
            let (at, up) = lay.hit_for(point(px(0.0), eff.top() - b.top()));
            let y = b.top() + lay.caret_rect(at, up).origin.y;
            (at, up, y)
        });

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let y_read = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.has_pending_pin());
            let (b, lay) = e.painted.get(&p_tall).expect("tall paragraph painted in Read");
            b.top() + lay.caret_rect(char_at, up).origin.y
        });
        assert!(
            f32::from(y_read - y0).abs() <= 1.0,
            "Edit -> Read jumped inside tall paragraph: y0={y0:?} y_read={y_read:?}"
        );

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let y_edit = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.has_pending_pin());
            let (b, lay) = e.painted.get(&p_tall).expect("tall paragraph painted back in Edit");
            b.top() + lay.caret_rect(char_at, up).origin.y
        });
        assert!(
            f32::from(y_edit - y0).abs() <= 1.0,
            "Read -> Edit jumped inside tall paragraph: y0={y0:?} y_edit={y_edit:?}"
        );

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let pin = e.capture_mode_reading_pin().expect("pin captured");
                e.install_mode_reading_pin(pin, false);
                assert!(e.has_pending_pin());
                e.note_manual_scroll(cx);
                assert!(!e.has_pending_pin());
            });
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_first_frame_keeps_reading_line_in_long_list() {
        use gpui::size;
        use marklore_core::edit::{Step, TextPath};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = modepin_list_note();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("Note.md"),
                text,
                None,
                modepin_style(),
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let p50 = TextPath { block: 0, steps: vec![Step::List(50, 0)], cell: None };
        scroll_path_near_top(vcx, &ed, &p50, px(12.0));

        let y0 = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let eff = e.effective_drag_viewport();
            let b = e.painted.get(&p50).expect("entry 50 painted in Edit").0;
            assert!(
                b.top() >= eff.top() - px(4.0) && b.top() < eff.top() + px(40.0),
                "entry 50 should sit near viewport top: top={:?}, eff={:?}",
                b.top(),
                eff.top()
            );
            b.top()
        });

        switch_and_check_every_frame(vcx, &ed, Mode::Read, &p50, y0, "long list Edit -> Read");
        switch_and_check_every_frame(vcx, &ed, Mode::Edit, &p50, y0, "long list Read -> Edit");
    }

    /// An empty formula box goes when Read opens, and its block with it: the
    /// line read below it stays where it was.
    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_keeps_the_line_below_an_empty_formula_box() {
        use gpui::size;
        use marklore_core::edit::{Caret, TextPath};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text: String = (0..60).map(|i| format!("Paragraph {i} here\n\n")).collect();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(PathBuf::from("Note.md"), text, None, modepin_style(), "test", 18, PathBuf::new(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(Mode::Edit, w, cx);
                let at = e.doc.flat(&TextPath::top(20)).unwrap().text.len();
                e.move_to(Caret { path: TextPath::top(20), at }, false, cx);
                e.apply_inline_math(cx);
                assert!(e.upgrade_math_pop_to_display(cx));
                e.clear_pending_reveal();
            });
        });
        settle_mode_pin(vcx, &ed);

        let line = |e: &Editor| {
            let at = |ix: &usize| e.doc.flat(&TextPath::top(*ix)).is_some_and(|f| f.text == "Paragraph 21 here");
            TextPath::top((0..e.doc.blocks.len()).find(at).expect("the line below the box"))
        };
        let with_box = vcx.update(|_, cx| line(ed.read(cx)));
        assert_eq!(with_box, TextPath::top(22));
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset { item_ix: with_box.block, offset_in_item: px(0.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                let eff_top = e.effective_drag_viewport().top();
                let b = e.painted.get(&with_box).expect("the line painted at the top").0;
                e.list.scroll_by(b.top() - eff_top - px(12.0));
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let y0 = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.math_pop.is_some());
            e.painted.get(&with_box).expect("the line painted in Edit").0.top()
        });

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx));
        });
        settle_mode_pin(vcx, &ed);
        let y_read = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.has_pending_pin());
            let path = line(e);
            assert_eq!(path, TextPath::top(21));
            e.painted.get(&path).expect("the line painted in Read").0.top()
        });
        assert!(f32::from(y_read - y0).abs() <= 1.0, "the line moved: y0={y0:?} y_read={y_read:?}");
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_first_frame_keeps_reading_line_in_mixed_blocks() {
        use gpui::size;
        use marklore_core::edit::TextPath;
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = modepin_mixed_note();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("Mixed.md"),
                text,
                None,
                modepin_style(),
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
        });
        settle_mode_pin(vcx, &ed);

        let target_ix = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let ix = (0..e.doc.blocks.len())
                .find(|&ix| {
                    e.doc
                        .flat(&TextPath::top(ix))
                        .is_some_and(|f| f.text.contains("Target reading heading"))
                })
                .expect("target heading block");
            assert!(
                ix > e.doc.blocks.len() / 2,
                "target heading should be in lower half: ix={ix} len={}",
                e.doc.blocks.len()
            );
            ix
        });
        let target_path = TextPath::top(target_ix);
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(ListOffset {
                    item_ix: target_ix.saturating_sub(1),
                    offset_in_item: px(0.0),
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        for _ in 0..4 {
            let settled = vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    let eff_top = e.effective_drag_viewport().top();
                    if let Some((b, _)) = e.painted.get(&target_path) {
                        let dy = b.top() - (eff_top + px(12.0));
                        if f32::from(dy).abs() <= 0.5 {
                            return true;
                        }
                        e.list.scroll_by(dy);
                        cx.notify();
                    } else {
                        e.list.scroll_by(px(120.0));
                        cx.notify();
                    }
                    false
                })
            });
            vcx.run_until_parked();
            if settled {
                break;
            }
        }

        let y0 = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let eff = e.effective_drag_viewport();
            let b = e.painted.get(&target_path).expect("target heading painted in Edit").0;
            assert!(
                b.top() >= eff.top() - px(4.0) && b.top() < eff.top() + px(40.0),
                "target heading should sit near viewport top: top={:?}, eff={:?}",
                b.top(),
                eff.top()
            );
            b.top()
        });

        switch_and_check_every_frame(vcx, &ed, Mode::Read, &target_path, y0, "mixed blocks Edit -> Read");
        switch_and_check_every_frame(vcx, &ed, Mode::Edit, &target_path, y0, "mixed blocks Read -> Edit");
    }

    #[test]
    #[cfg(feature = "shot")]
    fn edit_read_switch_first_frame_keeps_reading_line_with_split_source_pane() {
        use gpui::size;
        use marklore_core::edit::{Step, TextPath};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = modepin_list_note();
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = cx.new(|cx| {
                Editor::from_text(
                    PathBuf::from("Note.md"),
                    text,
                    None,
                    modepin_style(),
                    "test",
                    18,
                    PathBuf::new(),
                    cx,
                )
            });
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            SplitHost(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.modes.rich_ok = false;
                e.modes.rich_blocked = true;
                e.set_mode(Mode::Edit, w, cx);
            });
        });
        vcx.run_until_parked();

        let p50 = TextPath { block: 0, steps: vec![Step::List(50, 0)], cell: None };
        scroll_path_near_top(vcx, &ed, &p50, px(12.0));

        let (y0, edit_w) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.is_split_shown());
            let w = e.list.viewport_bounds().size.width;
            assert!(w < px(600.0), "split preview should be narrowed: {w:?}");
            (e.painted.get(&p50).expect("entry 50 painted in split Edit").0.top(), w)
        });

        switch_and_check_every_frame(vcx, &ed, Mode::Read, &p50, y0, "split Edit -> Read");
        let read_w = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(!e.is_split_shown());
            e.list.viewport_bounds().size.width
        });
        assert!(
            read_w > edit_w + px(200.0),
            "Read mode should widen preview: edit_w={edit_w:?} read_w={read_w:?}"
        );

        switch_and_check_every_frame(vcx, &ed, Mode::Edit, &p50, y0, "Read -> split Edit");
        let edit_w2 = vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.is_split_shown());
            e.list.viewport_bounds().size.width
        });
        assert!(edit_w2 < px(600.0));
    }

    #[test]
    fn pending_ranges_follow_only_their_own_splice() {
        use crate::motion::ListRow;
        for (edit, expected) in [
            ((2, 2, 4), vec![5..9]),
            ((5, 5, 6), vec![3..5, 6..8]),
            ((3, 7, 3), vec![]),
            ((5, 6, 6), vec![3..5, 6..7]),
            ((7, 9, 7), vec![3..7]),
        ] {
            let mut d = HeightDirty::default();
            d.mark_range(DocBlock(3)..DocBlock(7), None);
            d.mark_list_range(ListRow(3)..ListRow(7));
            d.remap_edit(edit.0, edit.1, edit.2, &mut None);
            d.remap_list_rows(Some(edit));
            let (_, _, _, blocks, rows) = d.take();
            assert_eq!(blocks.into_iter().map(|r| r.start.0..r.end.0).collect::<Vec<_>>(), expected);
            assert_eq!(rows.into_iter().map(|r| r.start.0..r.end.0).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn height_dirty_remaps_edits_and_resets() {
        let mut d = HeightDirty::default();
        d.mark_row(DocBlock(5), None);
        d.mark_row(DocBlock(10), Some(1));
        d.mark_row(DocBlock(15), Some(1));
        d.mark_range(DocBlock(8)..DocBlock(16), None);
        d.mark_list_range(crate::motion::ListRow(3)..crate::motion::ListRow(4));
        d.set_last_visible(Some(20));
        d.set_last_fn_host(Some(19));
        d.record_live_rows(&[12, 18]);

        // Replace 9..12 with 9..10 (removes 2 blocks covering 10 and 11).
        d.remap_edit(9, 12, 10, &mut None);
        let (all, vp_h, rows, ranges, list_ranges) = d.take();
        assert!(!all && !vp_h);
        assert_eq!(rows, vec![DocBlock(5), DocBlock(13)]);
        assert_eq!(ranges, vec![DocBlock(8)..DocBlock(9), DocBlock(10)..DocBlock(14)]);
        assert_eq!(list_ranges, vec![crate::motion::ListRow(3)..crate::motion::ListRow(4)]);
        assert_eq!(d.take_keep_reading_line(), Some((vec![13], 1)));
        assert_eq!(d.set_last_visible(None), Some(18));
        assert_eq!(d.set_last_fn_host(None), Some(17));
        assert!(d.has_live_resized());
        d.requeue_live_resized();
        let (_, _, live_rows, _, _) = d.take();
        assert_eq!(live_rows, vec![DocBlock(10), DocBlock(16)]);

        d.mark_row(DocBlock(2), Some(3));
        d.mark_list_range(crate::motion::ListRow(7)..crate::motion::ListRow(8));
        d.set_last_visible(Some(4));
        d.reset();
        assert!(!d.is_dirty());
        assert!(d.take_keep_reading_line().is_none());
        assert_eq!(d.set_last_visible(None), None);
    }
}
