//! Owner-facing AI marks. All writes go to the AI store beside the session.

mod keys;
mod positions;
mod proposals;
mod review;
mod review_doc;
#[cfg(feature = "shot")]
#[path = "script/aimarks.rs"]
mod script;
#[cfg(feature = "shot")]
pub(crate) use script::{run_wait_reached, script_step};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Anchor, AnchoredPositionMode, AnyElement, App, Bounds, Context, Div, Entity, EntityId,
    FocusHandle, KeyBinding, KeyDownEvent, MouseButton, Pixels, Point, ScrollHandle, SharedString,
    Size, Stateful, Task, WeakEntity, Window, actions, anchored, deferred, div, point, px, size,
};
use marklore_ai::anchors::{self, Anchor as QuoteAnchor};
use marklore_ai::edits::unix;
use marklore_ai::marks::{self, Change, Mark, State};
use marklore_ai::store::Store;
use marklore_core::edit::{Caret, TextPath};
use marklore_core::i18n::{t, t_plural, tf};

use crate::appshell::Opener;
use crate::editor::{Editor, OpenDisposition, OpenTarget, on_open_click};
use crate::floating::{Align, BoundsCell, FloatSpec, Side, place_floating, record_bounds, record_scroll_bounds};
use crate::icons::{self, Icon};
use crate::linkpreview::{ContentsRow, ContentsSurface};
use crate::settings_ui::TemplateInput;
use crate::shell::Shell;
use crate::shell_style::{elevation, layout, radius, space, ui_font};
use crate::tooltip::Tooltip;
use crate::watch::Watcher;

use keys::{CardFocus, PanelFocus, ReviewScrollDir};
use positions::Positions;

actions!(
    ai_marks,
    [
        CreateMark,
        DismissMarks,
        PanelUp,
        PanelDown,
        PanelPageUp,
        PanelPageDown,
        PanelHome,
        PanelEnd,
        PanelTab,
        PanelShiftTab,
        PanelActivate,
        PanelOpenNewTab,
        CardTab,
        CardShiftTab,
        CardActivate,
        ProposalsMenuUp,
        ProposalsMenuDown,
        ProposalsMenuPageUp,
        ProposalsMenuPageDown,
        ProposalsMenuHome,
        ProposalsMenuEnd,
        ProposalsMenuConfirm,
        ProposalsMenuOpenNewTab,
        ProposalsMenuClose,
        RejectMenuUp,
        RejectMenuDown,
        RejectMenuConfirm,
        RejectMenuClose,
        ProposalScrollUp,
        ProposalScrollDown,
        ProposalScrollPageUp,
        ProposalScrollPageDown,
        ProposalScrollTop,
        ProposalScrollBottom,
        ProposalTab,
        ProposalShiftTab,
        ProposalActivate,
        ProposalNext,
        ProposalPrev,
        ProposalAcceptOne,
        ProposalRejectOne,
        ProposalExit,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-alt-m", CreateMark, None),
        KeyBinding::new("escape", DismissMarks, Some("AiMarks")),
        KeyBinding::new("escape", DismissMarks, Some("AiMarksPanel")),
        KeyBinding::new("up", PanelUp, Some("AiMarksPanel")),
        KeyBinding::new("down", PanelDown, Some("AiMarksPanel")),
        KeyBinding::new("pageup", PanelPageUp, Some("AiMarksPanel")),
        KeyBinding::new("pagedown", PanelPageDown, Some("AiMarksPanel")),
        KeyBinding::new("home", PanelHome, Some("AiMarksPanel")),
        KeyBinding::new("end", PanelEnd, Some("AiMarksPanel")),
        KeyBinding::new("tab", PanelTab, Some("AiMarksPanel")),
        KeyBinding::new("shift-tab", PanelShiftTab, Some("AiMarksPanel")),
        KeyBinding::new("enter", PanelActivate, Some("AiMarksPanel")),
        KeyBinding::new("ctrl-enter", PanelOpenNewTab, Some("AiMarksPanel")),
        KeyBinding::new("space", PanelActivate, Some("AiMarksPanel")),
        KeyBinding::new("escape", DismissMarks, Some("AiMarksCard")),
        KeyBinding::new("tab", CardTab, Some("AiMarksCard")),
        KeyBinding::new("shift-tab", CardShiftTab, Some("AiMarksCard")),
        KeyBinding::new("enter", CardActivate, Some("AiMarksCard")),
        KeyBinding::new("space", CardActivate, Some("AiMarksCard")),
        KeyBinding::new("up", ProposalsMenuUp, Some("ProposalsMenu")),
        KeyBinding::new("down", ProposalsMenuDown, Some("ProposalsMenu")),
        KeyBinding::new("pageup", ProposalsMenuPageUp, Some("ProposalsMenu")),
        KeyBinding::new("pagedown", ProposalsMenuPageDown, Some("ProposalsMenu")),
        KeyBinding::new("home", ProposalsMenuHome, Some("ProposalsMenu")),
        KeyBinding::new("end", ProposalsMenuEnd, Some("ProposalsMenu")),
        KeyBinding::new("tab", ProposalsMenuDown, Some("ProposalsMenu")),
        KeyBinding::new("shift-tab", ProposalsMenuUp, Some("ProposalsMenu")),
        KeyBinding::new("enter", ProposalsMenuConfirm, Some("ProposalsMenu")),
        KeyBinding::new("ctrl-enter", ProposalsMenuOpenNewTab, Some("ProposalsMenu")),
        KeyBinding::new("space", ProposalsMenuConfirm, Some("ProposalsMenu")),
        KeyBinding::new("escape", ProposalsMenuClose, Some("ProposalsMenu")),
        KeyBinding::new("up", RejectMenuUp, Some("ProposalRejectMenu")),
        KeyBinding::new("down", RejectMenuDown, Some("ProposalRejectMenu")),
        KeyBinding::new("tab", RejectMenuDown, Some("ProposalRejectMenu")),
        KeyBinding::new("shift-tab", RejectMenuUp, Some("ProposalRejectMenu")),
        KeyBinding::new("enter", RejectMenuConfirm, Some("ProposalRejectMenu")),
        KeyBinding::new("space", RejectMenuConfirm, Some("ProposalRejectMenu")),
        KeyBinding::new("escape", RejectMenuClose, Some("ProposalRejectMenu")),
        KeyBinding::new("up", ProposalScrollUp, Some("ProposalReview")),
        KeyBinding::new("down", ProposalScrollDown, Some("ProposalReview")),
        KeyBinding::new("pageup", ProposalScrollPageUp, Some("ProposalReview")),
        KeyBinding::new("pagedown", ProposalScrollPageDown, Some("ProposalReview")),
        KeyBinding::new("home", ProposalScrollTop, Some("ProposalReview")),
        KeyBinding::new("end", ProposalScrollBottom, Some("ProposalReview")),
        KeyBinding::new("tab", ProposalTab, Some("ProposalReview")),
        KeyBinding::new("shift-tab", ProposalShiftTab, Some("ProposalReview")),
        KeyBinding::new("enter", ProposalActivate, Some("ProposalReview")),
        KeyBinding::new("space", ProposalActivate, Some("ProposalReview")),
        KeyBinding::new("n", ProposalNext, Some("ProposalReview")),
        KeyBinding::new("j", ProposalNext, Some("ProposalReview")),
        KeyBinding::new("alt-down", ProposalNext, Some("ProposalReview")),
        KeyBinding::new("f7", ProposalNext, Some("ProposalReview")),
        KeyBinding::new("p", ProposalPrev, Some("ProposalReview")),
        KeyBinding::new("k", ProposalPrev, Some("ProposalReview")),
        KeyBinding::new("alt-up", ProposalPrev, Some("ProposalReview")),
        KeyBinding::new("shift-f7", ProposalPrev, Some("ProposalReview")),
        KeyBinding::new("a", ProposalAcceptOne, Some("ProposalReview")),
        KeyBinding::new("y", ProposalAcceptOne, Some("ProposalReview")),
        KeyBinding::new("r", ProposalRejectOne, Some("ProposalReview")),
        KeyBinding::new("x", ProposalRejectOne, Some("ProposalReview")),
        KeyBinding::new("escape", ProposalExit, Some("ProposalReview")),
    ]);
}

const CONTEXT_MS: u64 = 400;
const ASK: &str = "看一下 Marklore 的标记"; // i18n-key
const HINT: &str = "想让 AI 做什么…（Ctrl+Enter 保存）"; // i18n-key
const FOLLOW_UP: &str = "接着对 AI 说…（Ctrl+Enter 确定）"; // i18n-key
const CARD_W: f32 = 340.0;
const CARD_MAX_H: f32 = 520.0;
const PANEL_W: f32 = 380.0;
const PANEL_MAX_H: f32 = 640.0;

pub(crate) fn request_mark(window: &mut Window, cx: &mut App) {
    window.defer(cx, |window, cx| window.dispatch_action(Box::new(CreateMark), cx));
}

#[derive(Clone)]
pub(crate) struct Span {
    pub range: Range<usize>,
    pub id: String,
    pub taken: bool,
}

pub(crate) type RawMarkMap = HashMap<usize, Vec<Span>>;

#[derive(Default)]
pub(crate) struct EditorMarks {
    pub shell: Option<WeakEntity<Shell>>,
    pub spans: HashMap<TextPath, Vec<Span>>,
    pub raw: HashMap<TextPath, RawMarkMap>,
    pub raw_rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pub pressed_raw: Rc<RefCell<Option<String>>>,
    pub popup: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Editor {
    pub(crate) fn ai_mark_selection(&self) -> Option<(Caret, Caret)> {
        if let Some(sel) = self.sel_with_blocks() {
            return Some(sel);
        }
        let rect = self.cells.sel.as_ref()?;
        if self.sorted_order(&rect.table).is_some()
            && (rect.rows().count() > 1 || rect.cols().count() > 1)
        {
            return None;
        }
        let mut first = None;
        let mut last = None;
        for r in rect.rows() {
            for c in rect.cols() {
                let path = rect.cell((r, c));
                let len = self.flat_cached(&path).map_or(0, |f| f.text.len());
                if len > 0 {
                    first.get_or_insert_with(|| Caret { path: path.clone(), at: 0 });
                    last = Some(Caret { path, at: len });
                }
            }
        }
        first.zip(last)
    }

    /// The selection by its carets. A code block or display formula at one of
    /// its ends that is selected as a block counts with all its text.
    fn sel_with_blocks(&self) -> Option<(Caret, Caret)> {
        let Some(range) = self.selection_range() else { return self.sel() };
        let shown_as_written = |path: &TextPath| self.doc.is_code(path) || self.doc.is_math_display(path);
        let (mut a, mut b) = match self.sel() {
            Some(sel) => sel,
            None if shown_as_written(&range.start.path) => (range.start.clone(), range.end.clone()),
            None => return None,
        };
        if range.start_before && shown_as_written(&a.path) {
            a.at = 0;
        }
        if range.end_after && shown_as_written(&b.path) {
            b.at = self.flat_cached(&b.path)?.text.len();
        }
        (a != b).then_some((a, b))
    }

    fn ai_mark_selection_rect(&self, end: &Caret) -> Option<Bounds<Pixels>> {
        let span = if self.sel().is_some() {
            self.selected_in(&end.path)?
        } else {
            0..end.at
        };
        rect_at(self, &end.path, span)
    }
}

impl EditorMarks {
    pub(crate) fn open(shell: Option<WeakEntity<Shell>>, id: String, window: &Window, cx: &mut App) {
        if let Some(shell) = shell {
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |s, cx| s.open_ai_mark(&id, window, cx));
            });
        }
    }
}

#[derive(PartialEq, Eq)]
struct ContextTarget {
    editor: Option<EntityId>,
    file: Option<PathBuf>,
    selection: Option<(u64, Caret, Caret)>,
}

enum CardKind {
    New(QuoteAnchor, (Caret, Caret)),
    Existing { id: String, follow_up: bool },
}

struct Card {
    kind: CardKind,
    file: PathBuf,
    editor: EntityId,
    input: Option<Entity<TemplateInput>>,
    fallback: Option<Bounds<Pixels>>,
}

pub(crate) struct AiMarks {
    store: Store,
    records: Vec<Mark>,
    /// The marked notes that were not on the disk at the last refresh.
    missing: HashSet<PathBuf>,
    /// The active document and store revisions used to install its spans.
    generation: u64,
    placed: Option<(EntityId, u64, u64, bool)>,
    positions: Option<(EntityId, u64, Positions)>,
    passages: HashMap<String, Vec<(TextPath, Range<usize>)>>,
    /// The first text of a mark that begins in one no selection takes.
    raw_starts: HashMap<String, (TextPath, Range<usize>)>,
    /// Marks of the active document whose passage is no longer in it.
    lost: HashSet<String>,
    context: Option<ContextTarget>,
    context_task: Option<Task<()>>,
    context_serial: Arc<(AtomicU64, Mutex<()>)>,
    watcher: Option<Watcher>,
    refresh_task: Option<Task<()>>,
    card: Option<Card>,
    card_epoch: u64,
    panel: bool,
    busy: bool,
    run: Option<marks::RunSummary>,
    run_busy: bool,
    run_signal: crate::ai_runs::Signal,
    _run_notify_task: Task<()>,
    focus: FocusHandle,
    button_focus: FocusHandle,
    panel_scroll: ScrollHandle,
    panel_focus: Option<PanelFocus>,
    panel_child_ix: Rc<RefCell<HashMap<PanelFocus, usize>>>,
    card_focus: Option<CardFocus>,
    button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The pending proposals; refreshed with the marks, by the same watcher.
    proposals: Entity<review::Proposals>,
}

impl Drop for AiMarks {
    fn drop(&mut self) {
        self.run_signal.close();
    }
}

fn store_file(file: &Path) -> PathBuf {
    crate::ai_settings::plain(file).into()
}

fn same_note(a: &Path, b: &Path) -> bool {
    marklore_core::backlinks::same_path(&store_file(a), &store_file(b))
}

/// Which of `files` are not there. Asks the disk, so it belongs on a
/// background thread.
fn missing_notes<'a>(files: impl Iterator<Item = &'a PathBuf>) -> HashSet<PathBuf> {
    files.collect::<HashSet<_>>().into_iter().filter(|file| !file.is_file()).cloned().collect()
}

impl AiMarks {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Shell>) -> Self {
        let session = crate::session::session_path();
        let store = Store::beside_session(&session);
        let run_signal = crate::ai_runs::Signal::default();
        let wake = run_signal.clone();
        crate::ai_runs::set_notify(move || wake.wake());
        let listen = run_signal.clone();
        let run_notify_task = cx.spawn_in(window, async move |this, cx| {
            while listen.next().await {
                if this.update_in(cx, |s, window, cx| {
                    s.refresh_ai_marks(window, cx);
                }).is_err() {
                    break;
                }
            }
        });
        let watch_store = store.clone();
        let (watcher, inbox) = Watcher::new();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                watch_store.ensure_folder()
            }).await;
            let Ok(folder) = result else { return };
            let _ = this.update_in(cx, |s, window, cx| {
                if let Some(watcher) = &mut s.ai_marks.watcher {
                    watcher.follow(&BTreeSet::from([(folder.clone(), true)]));
                }
                s.refresh_ai_marks(window, cx);
            });
            while let Some(batch) = inbox.next().await {
                let mut access = false;
                let mut changed = batch.rescan;
                for change in batch.changes {
                    let Ok(relative) = change.path.strip_prefix(&folder) else { continue };
                    let Some(dir) = relative.iter().next().and_then(|s| s.to_str()) else { continue };
                    access |= dir == "access.json";
                    changed |= matches!(dir, "marks" | "proposals" | "runs")
                        && relative.extension().is_some_and(|ext| ext == "json");
                }
                if (access || changed) && this.update_in(cx, |s, window, cx| {
                    if access {
                        s.ai_marks.context = None;
                        s.sync_ai_marks(cx);
                    }
                    if changed {
                        s.refresh_ai_marks(window, cx);
                    }
                }).is_err() {
                    break;
                }
            }
        }).detach();
        cx.observe_window_activation(window, |s, window, cx| {
            if window.is_window_active() {
                s.refresh_ai_marks(window, cx);
            }
        }).detach();

        let shell = cx.weak_entity();
        let proposals = cx.new(|cx| review::Proposals::new(store.clone(), shell, cx));
        cx.observe(&proposals, |s, proposals, cx| {
            if !s.ai_marks.panel && !proposals.read(cx).is_menu_open() {
                s.close_marks_peek(cx);
            }
            cx.notify();
        }).detach();
        Self {
            store,
            records: Vec::new(),
            missing: HashSet::new(),
            generation: 0,
            placed: None,
            positions: None,
            passages: HashMap::new(),
            raw_starts: HashMap::new(),
            lost: HashSet::new(),
            context: None,
            context_task: None,
            context_serial: Arc::default(),
            watcher: Some(watcher),
            refresh_task: None,
            card: None,
            card_epoch: 0,
            panel: false,
            busy: false,
            run: None,
            run_busy: false,
            run_signal,
            _run_notify_task: run_notify_task,
            focus: cx.focus_handle(),
            button_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            panel_scroll: ScrollHandle::new(),
            panel_focus: None,
            panel_child_ix: Rc::default(),
            card_focus: None,
            button_bounds: Rc::default(),
            bounds: Rc::default(),
            proposals,
        }
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// Whether the panel, a mark's card or a popup of the proposals is open.
    pub(crate) fn has_popup(&self, cx: &App) -> bool {
        self.panel || self.card.is_some() || self.proposals.read(cx).has_popup()
    }

    fn count(&self) -> usize {
        self.records.iter().filter(|m| m.state == State::Open).count()
    }

    fn answered(&self) -> bool {
        self.records.iter().any(|m| m.state == State::Replied)
    }

    fn record(&self, id: &str) -> Option<&Mark> {
        self.records.iter().find(|m| m.id == id)
    }

    fn positions<'a>(&'a mut self, id: EntityId, ed: &Editor) -> &'a mut Positions {
        if self.positions.as_ref().is_none_or(|(old, rev, _)| *old != id || *rev != ed.doc_rev()) {
            self.positions = Some((id, ed.doc_rev(), Positions::new(&ed.doc)));
        }
        &mut self.positions.as_mut().unwrap().2
    }
}

impl Shell {
    fn marked_tab(&self) -> Option<&crate::tabs::Tab> {
        self.active.and_then(|i| self.tabs.get(i)).filter(|t| t.editor().is_some())
    }

    pub(crate) fn refresh_ai_marks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_marks.proposals.update(cx, |p, cx| p.refresh(cx));
        let store = self.ai_marks.store.clone();
        self.ai_marks.refresh_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                marks::snapshot(&store).map(|snapshot| {
                    let missing = missing_notes(snapshot.marks.iter().map(|mark| &mark.file));
                    (snapshot, missing)
                })
            }).await;
            let _ = this.update_in(cx, |s, window, cx| match result {
                Ok((snapshot, missing)) => {
                    if s.ai_marks.missing != missing {
                        s.ai_marks.missing = missing;
                        s.close_marks_peek(cx);
                        cx.notify();
                    }
                    s.take_ai_marks(snapshot, window, cx);
                }
                Err(error) => crate::log(&format!("AI marks: {error}")),
            });
        }));
    }

    fn take_ai_marks(&mut self, snapshot: marks::Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        if snapshot.marks != self.ai_marks.records {
            if let Some(card) = &mut self.ai_marks.card
                && let CardKind::Existing { id, follow_up } = &card.kind
            {
                match snapshot.marks.iter().find(|m| m.id == *id) {
                    None => self.close_ai_marks(true, window, cx),
                    Some(mark) if !*follow_up && matches!(mark.state, State::Replied | State::Background) => {
                        if card.input.take().is_some() {
                            window.focus(&self.ai_marks.focus, cx);
                        }
                    }
                    _ => {}
                }
            }
            self.ai_marks.records = snapshot.marks;
            self.ai_marks.generation += 1;
            changed = true;
        }
        if snapshot.run != self.ai_marks.run {
            self.ai_marks.run = snapshot.run;
            changed = true;
        }
        if changed && self.ai_marks.panel {
            let order = self.ai_marks_panel_order();
            self.ai_marks.panel_focus = keys::reconcile_focus(&order, self.ai_marks.panel_focus.as_ref(), true);
            self.close_marks_peek(cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// The preview of the note at `path`, which the row `key` of the marks
    /// popup `list` painted at `popup` names, and whether its card is open.
    fn marks_note_peek(
        &self,
        list: EntityId,
        key: &str,
        path: &Path,
        popup: &BoundsCell,
        cx: &App,
    ) -> Option<(ContentsRow, bool)> {
        let peek = self.note_peek();
        let root = self.library_root_for(path).map(Path::to_path_buf);
        let row = ContentsRow::new(peek, list, key, path, root, cx)?
            .in_popup(ContentsSurface::AiMarks, popup.clone(), None, false);
        Some((row, peek.read(cx).contents_row(list) == Some(key)))
    }

    /// Whether `pos` is on the card opened from a marks popup: a press there
    /// is not outside the popup.
    fn is_over_marks_peek(&self, pos: Point<Pixels>, cx: &App) -> bool {
        let peek = self.note_peek().read(cx);
        peek.is_surface_active(ContentsSurface::AiMarks) && peek.contains_pointer(pos)
    }

    /// Closes the card opened from a marks popup, once this update is over: a
    /// popup is also dropped while the window is drawn. A dialog of the card
    /// itself drops the popup too, and keeps the card until it is answered.
    fn close_marks_peek(&self, cx: &mut Context<Self>) {
        let peek = self.note_peek().clone();
        cx.defer(move |cx| {
            peek.update(cx, |p, cx| {
                if !p.has_modal() {
                    p.close_contents_surface(ContentsSurface::AiMarks, cx);
                }
            });
        });
    }

    /// Called on active editor notifications and tab changes. Anchor
    /// resolution runs once per changed document or marks snapshot.
    pub(crate) fn sync_ai_marks_on_render(&mut self, cx: &mut Context<Self>) {
        let tab = self.marked_tab();
        let id = tab.and_then(crate::tabs::Tab::editor_id);
        let file = tab.filter(|t| !t.untitled).map(|t| t.path.as_path());
        let new_marks = self.ai_marks.placed.is_some_and(|(_, _, generation, _)| {
            generation != self.ai_marks.generation
        });
        if new_marks || self.ai_marks.context.as_ref().is_none_or(|old| {
            old.editor != id || old.file.as_deref() != file
        }) {
            self.sync_ai_marks(cx);
        }
    }

    pub(crate) fn sync_ai_marks(&mut self, cx: &mut Context<Self>) {
        let tab = self.marked_tab();
        let editor = tab.and_then(|t| t.editor().cloned());
        let file = tab.filter(|t| !t.untitled).map(|t| t.path.clone());
        let file_changed = self.ai_marks.context.as_ref().and_then(|old| old.file.as_deref()) != file.as_deref();
        let info = editor.as_ref().map(|editor| {
            let ed = editor.read(cx);
            let reviewing = self.is_reviewing(editor.entity_id(), cx);
            (editor.entity_id(), ed.doc_rev(), ed.is_diff() || ed.modes.is_source() || reviewing)
        });
        let placed = info.map(|(id, rev, hidden)| (id, rev, self.ai_marks.generation, hidden));
        if placed != self.ai_marks.placed || file_changed {
            self.ai_marks.placed = placed;
            self.ai_marks.passages.clear();
            self.ai_marks.raw_starts.clear();
            let was_lost = std::mem::take(&mut self.ai_marks.lost);
            if let (Some(editor), Some((id, _, hidden))) = (&editor, info) {
                let marks: Vec<_> = self.ai_marks.records.iter().filter(|m| {
                    !hidden && file.as_deref().is_some_and(|f| same_note(f, &m.file))
                }).cloned().collect();
                let mut spans: HashMap<TextPath, Vec<Span>> = HashMap::new();
                let mut raw: HashMap<TextPath, RawMarkMap> = HashMap::new();
                let mut passages = Vec::new();
                let mut raw_starts = Vec::new();
                let mut lost = HashSet::new();
                let ed = editor.read(cx);
                for mark in marks {
                    let positions = self.ai_marks.positions(id, ed);
                    let anchor = &mark.anchor;
                    if let Some(at) = anchors::locate_anchor(&positions.text, &anchor.quote, &anchor.prefix, &anchor.suffix) {
                        let taken = matches!(mark.state, State::Proposed | State::Background);
                        let mut rich = positions.rich(&ed.doc, at.clone());
                        // What a selection takes in raw HTML is a text of the note like any other.
                        let mut raw_hits = positions.raw_rich(&ed.doc, at);
                        raw_hits.retain(|(raw_path, number, range)| {
                            let selectable = ed.raw_html_slots_cached(raw_path).is_some_and(|texts| *number < texts.slots.len());
                            if selectable {
                                rich.push((marklore_core::Document::raw_html_path(raw_path, *number), range.clone()));
                            }
                            !selectable
                        });
                        rich.sort_by(|(a, x), (b, y)| a.cmp(b).then(x.start.cmp(&y.start)));
                        for (path, range) in &rich {
                            spans.entry(path.clone()).or_default().push(Span {
                                id: mark.id.clone(),
                                range: range.clone(),
                                taken,
                            });
                        }
                        if let Some((raw_path, number, range)) = raw_hits.first() {
                            let start = marklore_core::Document::raw_html_path(raw_path, *number);
                            if rich.first().is_none_or(|(path, _)| start < *path) {
                                raw_starts.push((mark.id.clone(), (start, range.clone())));
                            }
                        }
                        if !rich.is_empty() {
                            passages.push((mark.id.clone(), rich));
                        }
                        for (path, slot, range) in raw_hits {
                            raw.entry(path).or_default().entry(slot).or_default().push(Span {
                                id: mark.id.clone(),
                                range,
                                taken,
                            });
                        }
                    } else {
                        lost.insert(mark.id.clone());
                    }
                }
                self.ai_marks.lost = lost;
                for (id, rich) in passages {
                    self.ai_marks.passages.insert(id, rich);
                }
                for (id, entry) in raw_starts {
                    self.ai_marks.raw_starts.insert(id, entry);
                }
                if !spans.is_empty() || !ed.ai_marks.spans.is_empty()
                    || !raw.is_empty() || !ed.ai_marks.raw.is_empty()
                {
                    editor.update(cx, |ed, cx| {
                        ed.ai_marks.spans = spans;
                        ed.ai_marks.raw = raw;
                        ed.prune_stale_ai_mark_reveal();
                        cx.notify();
                    });
                }
            }
            if self.ai_marks.lost != was_lost && (self.ai_marks.panel || self.ai_marks.card.is_some()) {
                cx.notify();
            }
        }
        if self.ai_marks.card.as_ref().is_some_and(|card| {
            info.is_none_or(|(id, _, hidden)| id != card.editor || hidden)
                || file.as_deref().is_none_or(|f| !same_note(f, &card.file))
                || matches!(&card.kind, CardKind::Existing { id, .. } if self.ai_marks.record(id).is_none())
        }) {
            self.ai_marks.card = None;
            self.ai_marks.bounds.set(None);
        }
        let selection = info.filter(|(_, _, hidden)| !hidden && file.is_some())
            .and_then(|(_, rev, _)| editor.as_ref()?.read(cx).ai_mark_selection().map(|(a, b)| (rev, a, b)));
        let id = info.map(|(id, _, _)| id);
        if self.ai_marks.context.as_ref().is_none_or(|old| old.editor != id || file_changed || old.selection != selection) {
            self.ai_marks.context = Some(ContextTarget { editor: id, file, selection });
            self.schedule_ai_context(cx);
        }
    }

    fn schedule_ai_context(&mut self, cx: &mut Context<Self>) {
        let serial = self.ai_marks.context_serial.clone();
        let generation = serial.0.fetch_add(1, Ordering::Relaxed) + 1;
        self.ai_marks.context_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(CONTEXT_MS)).await;
            let Ok(Some((store, file, selection))) = this.update(cx, |s, cx| s.ai_context_payload(cx)) else { return };
            cx.background_executor().spawn(async move {
                let Ok(_lock) = serial.1.lock() else { return };
                if serial.0.load(Ordering::Relaxed) != generation {
                    return;
                }
                if let Err(error) = marks::write_context(&store, file.as_deref(), selection.as_ref().map(|(text, at)| (text.as_str(), *at))) {
                    crate::log(&format!("AI context: {error}"));
                }
            }).await;
        }));
    }

    fn ai_context_payload(&mut self, cx: &App) -> Option<(Store, Option<PathBuf>, Option<(String, usize)>)> {
        let target = self.ai_marks.context.as_ref()?;
        let file = target.file.as_deref().map(store_file);
        let selection = target.selection.clone().and_then(|(rev, a, b)| {
            let editor = self.editor()?.clone();
            let ed = editor.read(cx);
            if ed.doc_rev() != rev {
                return None;
            }
            let p = self.ai_marks.positions(editor.entity_id(), ed);
            let span = p.selected(&ed.doc, &a, &b)?;
            // The assistant's tools count in the note's text with `\n` line ends.
            let from = unix(&p.text[..span.start]).encode_utf16().count();
            Some((unix(&p.text[span]).into_owned(), from))
        });
        Some((self.ai_marks.store.clone(), file, selection))
    }

    pub(crate) fn new_ai_mark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal(cx) {
            return;
        }
        let Some(tab) = self.marked_tab() else { return };
        if tab.untitled {
            return self.show_toast(t("请先保存笔记，再标记"), false, cx);
        }
        let file = store_file(&tab.path);
        let Some(editor) = tab.editor().cloned() else { return };
        let ed = editor.read(cx);
        if ed.is_diff() {
            return self.show_toast(t("审阅 AI 提议时不能标记"), false, cx);
        }
        let Some((a, b)) = ed.ai_mark_selection().filter(|_| !ed.modes.is_source()) else {
            return self.show_toast(t("先选中要标记的文字"), false, cx);
        };
        let fallback = ed.ai_mark_selection_rect(&b);
        let p = self.ai_marks.positions(editor.entity_id(), ed);
        let Some(span) = p.selected(&ed.doc, &a, &b) else {
            return self.show_toast(t("先选中要标记的文字"), false, cx);
        };
        if p.text[span.clone()].encode_utf16().count() > anchors::MAX_QUOTE {
            return self.show_toast(t("标记的文字太长，请选短一些"), false, cx);
        }
        let anchor = anchors::anchor_of(&p.text, span);
        let input = Self::ai_mark_input(String::new(), t(HINT), cx);
        self.show_ai_card(Card {
            kind: CardKind::New(anchor, (a, b)),
            file,
            editor: editor.entity_id(),
            input: Some(input),
            fallback,
        }, window, cx);
    }

    fn ai_mark_input(text: String, hint: &'static str, cx: &mut Context<Self>) -> Entity<TemplateInput> {
        let shell = cx.weak_entity();
        let font = ui_font(cx);
        cx.new(|cx| TemplateInput::for_mark(shell, text, hint, font, cx))
    }

    fn show_ai_card(&mut self, card: Card, window: &mut Window, cx: &mut Context<Self>) {
        self.close_marks_peek(cx);
        self.ai_marks.panel = false;
        self.ai_marks.panel_focus = None;
        self.ai_marks.bounds.set(None);
        let replied = matches!(&card.kind, CardKind::Existing { id, .. }
            if self.ai_marks.record(id).is_some_and(|m| m.state == State::Replied));
        self.ai_marks.card_focus = card.input.is_none()
            .then_some(if replied { CardFocus::FollowUp } else { CardFocus::Remove });
        let focus = card.input.as_ref().map(|i| i.read(cx).focus.clone())
            .unwrap_or_else(|| self.ai_marks.focus.clone());
        self.ai_marks.card = Some(card);
        self.ai_marks.card_epoch += 1;
        window.focus(&focus, cx);
        cx.notify();
    }

    fn open_ai_mark(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal(cx) {
            return;
        }
        let Some(mark) = self.ai_marks.record(id).cloned() else { return };
        let Some(tab) = self.marked_tab().filter(|t| same_note(&t.path, &mark.file)) else { return };
        let file = store_file(&tab.path);
        let Some(editor) = tab.editor_id() else { return };
        let input = matches!(mark.state, State::Open | State::Proposed)
            .then(|| Self::ai_mark_input(mark.text, t(HINT), cx));
        self.show_ai_card(Card {
            kind: CardKind::Existing { id: mark.id, follow_up: false },
            file,
            editor,
            input,
            fallback: None,
        }, window, cx);
    }

    fn reveal_ai_mark(&mut self, id: &str, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mark) = self.ai_marks.record(id).cloned() else { return };
        self.close_ai_marks(false, window, cx);
        if self.active_path().is_none_or(|p| !same_note(p, &mark.file)) {
            self.follow_link(OpenTarget::note(&mark.file), disposition, Opener::Elsewhere, window, cx);
        }
        let Some(editor) = self.editor().cloned()
            .filter(|e| same_note(&e.read(cx).file, &mark.file)) else { return };
        if editor.read(cx).modes.is_source() && !editor.read(cx).is_diff() {
            editor.update(cx, |ed, cx| ed.set_mode(crate::modes::Mode::Read, window, cx));
        }
        self.sync_ai_marks(cx);
        if let Some((path, range)) = self.ai_marks.raw_starts.get(id).cloned() {
            let mark_id = id.to_owned();
            editor.update(cx, |ed, cx| ed.reveal_ai_mark_by_id(mark_id, path, range, false, window, cx));
        } else if let Some((path, range)) = self.ai_marks.passages.get(id).and_then(|p| p.first()).cloned() {
            let mark_id = id.to_owned();
            editor.update(cx, |ed, cx| ed.reveal_ai_mark_by_id(mark_id, path, range, true, window, cx));
        }
        let id = id.to_owned();
        let shell = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = shell.update(cx, |s, cx| s.open_ai_mark(&id, window, cx));
        });
        cx.notify();
    }

    fn ai_follow_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = Self::ai_mark_input(String::new(), t(FOLLOW_UP), cx);
        if let Some(card) = &mut self.ai_marks.card
            && let CardKind::Existing { follow_up, .. } = &mut card.kind
        {
            *follow_up = true;
            let focus = input.read(cx).focus.clone();
            window.focus(&focus, cx);
            card.input = Some(input);
            cx.notify();
        }
    }

    pub(crate) fn save_ai_mark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = &self.ai_marks.card else { return };
        let Some(input) = &card.input else { return };
        let input = input.read(cx);
        let text = input.buf.text.trim().to_owned();
        if text.is_empty() {
            let focus = input.focus.clone();
            window.focus(&focus, cx);
            return;
        }
        let file = card.file.clone();
        let (change, added) = match &card.kind {
            CardKind::New(anchor, _) => (Change::Add { anchor: anchor.clone(), text }, true),
            CardKind::Existing { id, follow_up } => {
                if !follow_up && self.ai_marks.record(id).is_some_and(|m| m.text == text) {
                    return self.close_ai_marks(true, window, cx);
                }
                (Change::Edit { id: id.clone(), text }, false)
            }
        };
        self.change_ai_mark(file, change, added, window, cx);
    }

    fn remove_ai_mark(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mark) = self.ai_marks.record(id) {
            self.change_ai_mark(mark.file.clone(), Change::Remove { id: id.to_owned() }, false, window, cx);
        }
    }

    fn change_ai_mark(&mut self, file: PathBuf, change: Change, added: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.busy {
            return;
        }
        self.ai_marks.busy = true;
        let card_epoch = self.ai_marks.card.as_ref().map(|_| self.ai_marks.card_epoch);
        let store = self.ai_marks.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                marks::change(&store, &file, change)?;
                marks::snapshot(&store)
            }).await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.ai_marks.busy = false;
                match result {
                    Ok(snapshot) => {
                        s.take_ai_marks(snapshot, window, cx);
                        if card_epoch == Some(s.ai_marks.card_epoch) && s.ai_marks.card.is_some() {
                            s.close_ai_marks(true, window, cx);
                        }
                        if added {
                            s.show_toast(tf!("已存为标记，{} 条待处理", s.ai_marks.count()), false, cx);
                        }
                    }
                    Err(error) => s.show_toast(error.to_string(), false, cx),
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(crate) fn open_ai_marks_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal(cx) {
            return;
        }
        self.close_tree_menu(false, window, cx);
        self.close_tab_menu(false, window, cx);
        self.close_marks_peek(cx);
        self.ai_marks.proposals.update(cx, |p, cx| p.set_menu_open(false, cx));
        self.ai_marks.card = None;
        self.ai_marks.card_focus = None;
        self.ai_marks.panel = true;
        let first_mark = self.ai_marks_grouped_ids().into_iter().next();
        self.ai_marks.panel_focus = Some(first_mark.map_or(PanelFocus::Close, PanelFocus::Mark));
        self.ai_marks.panel_scroll.scroll_to_item(0);
        window.focus(&self.ai_marks.focus, cx);
        self.refresh_ai_marks(window, cx);
        cx.notify();
    }

    fn run_ai_op(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl std::future::Future<Output = marklore_ai::store::Result<()>> + 'static,
    ) {
        self.ai_marks.run_busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.ai_marks.run_busy = false;
                if let Err(error) = result {
                    s.show_toast(error.to_string(), false, cx);
                }
                s.refresh_ai_marks(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The assistant reads the marked notes from their files: whether an open
    /// one holds changes its file does not have yet.
    fn marked_note_unsaved(&self, cx: &App) -> bool {
        self.tabs.iter().any(|tab| {
            tab.editor().is_some_and(|editor| {
                self.ai_marks.records.iter().any(|m| m.state == State::Open && same_note(&m.file, &tab.path))
                    && editor.read(cx).has_changes()
            })
        })
    }

    fn copy_ai_ask(&mut self, cx: &mut Context<Self>) {
        crate::editor::copy_text_or_test(t(ASK), cx);
        let said = if self.marked_note_unsaved(cx) {
            t("已复制；有标记的笔记还没有保存，请先保存")
        } else {
            t("已复制，粘贴到 AI 的对话里")
        };
        self.show_toast(said, false, cx);
    }

    pub(crate) fn start_ai_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.run_busy
            || self.ai_marks.run.as_ref().is_some_and(|r| r.status == marks::RunStatus::Running)
        {
            return;
        }
        if self.marked_note_unsaved(cx) {
            return self.show_toast(t("有标记的笔记还没有保存，请先保存"), false, cx);
        }
        let task = crate::ai_runs::start(cx.background_executor());
        self.run_ai_op(window, cx, async move { task.await.map(|_| ()) });
    }

    pub(crate) fn stop_ai_run(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.run_busy {
            return;
        }
        let task = crate::ai_runs::stop(cx.background_executor(), id);
        self.run_ai_op(window, cx, task);
    }

    pub(crate) fn dismiss_ai_run(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.run_busy {
            return;
        }
        let task = crate::ai_runs::dismiss(cx.background_executor(), id);
        self.run_ai_op(window, cx, task);
    }

    pub(crate) fn close_ai_marks(&mut self, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.ai_marks.card.take().is_some() || self.ai_marks.panel;
        self.ai_marks.panel = false;
        self.ai_marks.panel_focus = None;
        self.ai_marks.card_focus = None;
        self.ai_marks.bounds.set(None);
        if open {
            self.close_marks_peek(cx);
            if restore {
                self.restore_focus(window, cx);
            }
            cx.notify();
        }
    }

    fn ai_marks_grouped_ids(&self) -> Vec<String> {
        let mut groups: Vec<(&Path, Vec<String>)> = Vec::new();
        for mark in &self.ai_marks.records {
            if let Some((_, ids)) = groups.iter_mut().find(|(p, _)| same_note(p, &mark.file)) {
                ids.push(mark.id.clone());
            } else {
                groups.push((&mark.file, vec![mark.id.clone()]));
            }
        }
        groups.into_iter().flat_map(|(_, ids)| ids).collect()
    }

    fn ai_marks_panel_order(&self) -> Vec<PanelFocus> {
        let ids = self.ai_marks_grouped_ids();
        let running = self.ai_marks.run.as_ref().is_some_and(|r| r.status == marks::RunStatus::Running);
        let finished = self.ai_marks.run.as_ref().is_some_and(|r| r.status != marks::RunStatus::Running);
        keys::panel_focus_order(running, finished, self.ai_marks.run_busy, &ids, self.ai_marks.count())
    }

    fn reveal_ai_panel_focus(&self) {
        if let Some(target) = &self.ai_marks.panel_focus
            && let Some(&ix) = self.ai_marks.panel_child_ix.borrow().get(target)
        {
            self.ai_marks.panel_scroll.scroll_to_item(ix);
        }
    }

    fn step_ai_panel_marks(&mut self, delta: isize, jump_edge: Option<bool>, cx: &mut Context<Self>) {
        let ids = self.ai_marks_grouped_ids();
        if let Some(next) = keys::step_panel_marks(self.ai_marks.panel_focus.as_ref(), &ids, delta, jump_edge) {
            self.ai_marks.panel_focus = Some(next);
            self.reveal_ai_panel_focus();
            cx.notify();
        }
    }

    fn tab_ai_panel(&mut self, backward: bool, cx: &mut Context<Self>) {
        let order = self.ai_marks_panel_order();
        if let Some(next) = keys::step_wrap(&order, self.ai_marks.panel_focus.as_ref(), backward) {
            self.ai_marks.panel_focus = Some(next);
            self.reveal_ai_panel_focus();
            cx.notify();
        }
    }

    fn activate_ai_panel_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.ai_marks.panel_focus.clone() else { return };
        match focus {
            PanelFocus::Close => self.close_ai_marks(true, window, cx),
            PanelFocus::RunStop => {
                if let Some(id) = self.ai_marks.run.as_ref().map(|r| r.id.clone()) {
                    self.stop_ai_run(id, window, cx);
                }
            }
            PanelFocus::RunDismiss => {
                if let Some(id) = self.ai_marks.run.as_ref().map(|r| r.id.clone()) {
                    self.dismiss_ai_run(id, window, cx);
                }
            }
            PanelFocus::Mark(id) => self.reveal_ai_mark(&id, OpenDisposition::Default, window, cx),
            PanelFocus::RemoveMark(id) => self.remove_ai_mark(&id, window, cx),
            PanelFocus::CopyAsk => self.copy_ai_ask(cx),
            PanelFocus::StartRun => self.start_ai_run(window, cx),
        }
    }

    fn tab_ai_card(&mut self, backward: bool, cx: &mut Context<Self>) {
        let replied = self.ai_marks.card.as_ref().is_some_and(|c| {
            matches!(&c.kind, CardKind::Existing { id, .. }
                if self.ai_marks.record(id).is_some_and(|m| m.state == State::Replied))
        });
        let order = keys::card_focus_order(replied);
        if let Some(next) = keys::step_wrap(&order, self.ai_marks.card_focus.as_ref(), backward) {
            self.ai_marks.card_focus = Some(next);
            cx.notify();
        }
    }

    fn activate_ai_card_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card_focus) = self.ai_marks.card_focus else { return };
        let Some(id) = self.ai_marks.card.as_ref().and_then(|c| match &c.kind {
            CardKind::Existing { id, .. } => Some(id.clone()),
            CardKind::New(..) => None,
        }) else {
            return;
        };
        match card_focus {
            CardFocus::FollowUp => self.ai_follow_up(window, cx),
            CardFocus::Remove => self.remove_ai_mark(&id, window, cx),
            CardFocus::Close => self.close_ai_marks(true, window, cx),
        }
    }
}

fn rect_at(ed: &Editor, path: &TextPath, span: Range<usize>) -> Option<Bounds<Pixels>> {
    let (bounds, lay) = ed.painted.get(path)?;
    let r = lay.rects(span).pop()?;
    Some(Bounds::new(bounds.origin + r.origin, r.size))
}

fn place_ai_marks_panel(trigger: Bounds<Pixels>, view: Size<Pixels>) -> (Point<Pixels>, Pixels) {
    let width = px(PANEL_W).min(view.width - px(layout::POPUP_CLAMP_MARGIN * 2.0));
    let shifted = Bounds::new(trigger.origin, size(trigger.size.width + px(space::S6), trigger.size.height));
    let spec = FloatSpec { align: Align::End, keep: Some(Side::Below), ..FloatSpec::in_window(shifted, size(width, px(0.0)), view, Side::Below) };
    (place_floating(spec).origin, width)
}

fn place_ai_mark_card(at: Option<Bounds<Pixels>>, height: Pixels, viewport: Bounds<Pixels>, view: Size<Pixels>) -> (Point<Pixels>, Anchor, Pixels) {
    let edge = px(layout::POPUP_CLAMP_MARGIN);
    let avail = if viewport.size.width > edge * 2.0 { viewport.size.width } else { view.width };
    let width = px(CARD_W).min(avail - edge * 2.0);
    let clip = Bounds::from_corners(point(viewport.left().max(px(0.0)), px(0.0)), point(viewport.right().min(view.width), view.height));
    let Some(at) = at else {
        let fb = Bounds::new(point(clip.right() - edge, viewport.top()), size(px(0.0), px(space::S1)));
        let spec = FloatSpec { align: Align::End, keep: Some(Side::Below), ..FloatSpec::new(fb, size(width, height), clip, Side::Below) };
        return (place_floating(spec).origin, Anchor::TopLeft, width);
    };
    let placed = place_floating(FloatSpec { inside: false, flip_on_overflow: true, ..FloatSpec::new(at, size(width, height), clip, Side::Below) });
    let (y, anchor) = match placed.side {
        Side::Above => (placed.origin.y + height, Anchor::BottomLeft),
        Side::Below | Side::Inside => (placed.origin.y, Anchor::TopLeft),
    };
    (point(placed.origin.x, y.max(edge)), anchor, width)
}

impl Shell {
    pub(crate) fn ai_marks_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let working = self
            .ai_marks
            .run
            .as_ref()
            .is_some_and(|r| r.status == marks::RunStatus::Running);
        if self.settings_panel.is_some()
            || (self.ai_marks.records.is_empty()
                && self.ai_marks.run.is_none()
                && self.marked_tab().is_none_or(|t| t.untitled))
        {
            return None;
        }
        let p = crate::theme::palette();
        let count = self.ai_marks.count();
        let answered = self.ai_marks.answered();
        let label = if answered {
            tf!("标记（{count} 条待处理；AI 有回复）", count => count)
        } else {
            tf!("标记（{count} 条待处理）", count => count)
        };
        let button = icons::standard_icon_box("ai-marks-button", Icon::Comment,
            if self.ai_marks.panel { p.accent } else { p.muted })
            .relative()
            .focusable()
            .track_focus(&self.ai_marks.button_focus)
            .border_1()
            .border_color(p.ink.opacity(0.0))
            .focus_visible(|s| s.border_color(p.accent))
            .tooltip(Tooltip::text(label))
            .hover(|s| s.bg(p.hover))
            .active(|s| s.bg(p.pressed))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|s, ev: &KeyDownEvent, window, cx| {
                let mods = &ev.keystroke.modifiers;
                if mods.control || mods.alt || mods.platform {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "enter" | "space" => {
                        cx.stop_propagation();
                        if s.ai_marks.panel {
                            s.close_ai_marks(true, window, cx);
                        } else {
                            s.open_ai_marks_panel(window, cx);
                        }
                    }
                    "escape" => {
                        cx.stop_propagation();
                        s.restore_focus(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_click(cx.listener(|s, _, window, cx| {
                if s.ai_marks.panel {
                    s.close_ai_marks(true, window, cx);
                } else {
                    s.open_ai_marks_panel(window, cx);
                }
            }))
            .child(record_bounds(self.ai_marks.button_bounds.clone(), None))
            .when(count > 0 || answered || working, |d| {
                let size = if count > 0 { crate::shell_style::ui_scale().aimark_badge } else { space::S2 };
                d.child(div().absolute().right_0().top_0()
                    .min_w(px(size)).h(px(size)).rounded(px(radius::PILL))
                    .flex().items_center().justify_center()
                    .bg(p.accent)
                    .text_color(p.paper).text_size(px(crate::shell_style::ui_scale().xs.size))
                    .font_features(crate::shell_style::tabular_nums())
                    .when(count > 0, |d| d.px(px(space::S1)).child(count.to_string())))
            });
        Some(button.into_any_element())
    }

    pub(crate) fn render_ai_marks(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.ai_marks.panel && self.ai_marks.card.is_none() {
            return None;
        }
        if self.has_l3_modal(cx) {
            self.ai_marks.card = None;
            self.ai_marks.panel = false;
            self.ai_marks.bounds.set(None);
            self.close_marks_peek(cx);
            return None;
        }
        let view = window.viewport_size();
        let edge = px(layout::POPUP_CLAMP_MARGIN);
        let panel = self.ai_marks.panel;
        let has_input = self.ai_marks.card.as_ref().is_some_and(|c| c.input.is_some());
        let mut popup = self.marks_surface(panel, has_input, cx).track_focus(&self.ai_marks.focus);
        let (position, anchor) = if panel {
            let trigger = self.ai_marks.button_bounds.get()?;
            let (position, width) = place_ai_marks_panel(trigger, view);
            popup = popup
                .w(width)
                .max_h((view.height * 0.75).min(px(PANEL_MAX_H)))
                .track_scroll(&self.ai_marks.panel_scroll)
                .children(self.ai_marks_panel_items(cx));
            (position, Anchor::TopLeft)
        } else {
            let card = self.ai_marks.card.as_ref()?;
            let ed = self.editor()?.read(cx);
            let viewport = ed.list.viewport_bounds();
            let limit = (view.height * 0.7).min(px(CARD_MAX_H));
            let at = match &card.kind {
                CardKind::New(_, (_, end)) => ed.ai_mark_selection_rect(end),
                CardKind::Existing { id, .. } => self.ai_marks.passages.get(id)
                    .and_then(|ranges| ranges.iter().rev().find_map(|(path, r)| rect_at(ed, path, r.clone())))
                    .or_else(|| ed.ai_marks.raw_rects.borrow().get(id).copied()),
            }.or(card.fallback);
            let height = self.ai_marks.bounds.get().map_or(px(160.0), |b| b.size.height);
            let (position, anchor, width) = place_ai_mark_card(at, height, viewport, view);
            let content = self.ai_mark_card(card, cx)?;
            popup = popup.w(width).max_h(limit).child(content);
            (position, anchor)
        };
        let trigger = self.ai_marks.button_bounds.clone();
        popup = popup
            .on_mouse_down_out(cx.listener(move |s, event: &gpui::MouseDownEvent, window, cx| {
                let on_trigger = panel && trigger.get().is_some_and(|b| b.contains(&event.position));
                if !on_trigger && !s.is_over_marks_peek(event.position, cx) {
                    s.close_ai_marks(false, window, cx);
                }
            }));
        let bounds = self.ai_marks.bounds.clone();
        let overlay = if panel {
            div()
                .child(popup)
                .child(record_scroll_bounds(bounds, self.ai_marks.panel_scroll.clone()))
                .child(crate::smooth_scroll::wheel_for_handle(
                    "ai-marks-smooth",
                    self.ai_marks.panel_scroll.clone(),
                    None,
                ))
                .into_any_element()
        } else {
            // Beside the card, not in it: it would count as content to scroll, and a
            // card that shows everything would still move by its padding.
            div()
                .relative()
                .child(crate::smooth_scroll::smooth_div("ai-marks-smooth", popup))
                .child(record_bounds(bounds, None))
                .into_any_element()
        };
        Some(deferred(anchored()
            .position_mode(AnchoredPositionMode::Window)
            .position(position)
            .anchor(anchor)
            .snap_to_window_with_margin(edge)
            .child(overlay))
            .with_priority(elevation::z::FLOAT_MENU)
            .into_any_element())
    }

    fn marks_surface(&self, panel: bool, has_input: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let ctx = if panel {
            "AiMarksPanel"
        } else if !has_input {
            "AiMarksCard"
        } else {
            "AiMarks"
        };
        let el = elevation::apply_depth(div().id("ai-marks-surface").relative().occlude().flex().flex_col()
            .overflow_y_scroll().rounded(px(radius::MD)).p(px(space::S3))
            .bg(p.paper).font(ui_font(cx)).text_size(px(md.size))
            .line_height(px(md.line_height)).text_color(p.ink),
            elevation::Elevation::L2, crate::theme::current());
        let mut el = keys::with_shot_probe(el, "ai-marks-surface")
            .key_context(ctx)
            .on_action(cx.listener(|s, _: &DismissMarks, window, cx| s.close_ai_marks(true, window, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        if panel {
            el = el
                .gap(px(space::S2))
                .on_action(cx.listener(|s, _: &PanelUp, _, cx| s.step_ai_panel_marks(-1, None, cx)))
                .on_action(cx.listener(|s, _: &PanelDown, _, cx| s.step_ai_panel_marks(1, None, cx)))
                .on_action(cx.listener(|s, _: &PanelPageUp, _, cx| s.step_ai_panel_marks(-4, None, cx)))
                .on_action(cx.listener(|s, _: &PanelPageDown, _, cx| s.step_ai_panel_marks(4, None, cx)))
                .on_action(cx.listener(|s, _: &PanelHome, _, cx| s.step_ai_panel_marks(0, Some(false), cx)))
                .on_action(cx.listener(|s, _: &PanelEnd, _, cx| s.step_ai_panel_marks(0, Some(true), cx)))
                .on_action(cx.listener(|s, _: &PanelTab, _, cx| s.tab_ai_panel(false, cx)))
                .on_action(cx.listener(|s, _: &PanelShiftTab, _, cx| s.tab_ai_panel(true, cx)))
                .on_action(cx.listener(|s, _: &PanelOpenNewTab, w, cx| {
                    cx.stop_propagation();
                    if let Some(PanelFocus::Mark(id)) = s.ai_marks.panel_focus.clone() {
                        s.reveal_ai_mark(&id, OpenDisposition::NewTab, w, cx);
                    }
                }))
                .on_action(cx.listener(|s, _: &PanelActivate, w, cx| s.activate_ai_panel_focus(w, cx)));
        } else if !has_input {
            el = el
                .on_action(cx.listener(|s, _: &CardTab, _, cx| s.tab_ai_card(false, cx)))
                .on_action(cx.listener(|s, _: &CardShiftTab, _, cx| s.tab_ai_card(true, cx)))
                .on_action(cx.listener(|s, _: &CardActivate, w, cx| s.activate_ai_card_focus(w, cx)));
        }
        el
    }

    fn ai_marks_card_btn_focused(&self, target: CardFocus) -> bool {
        self.ai_marks.card.as_ref().is_some_and(|c| c.input.is_none())
            && self.ai_marks.card_focus == Some(target)
    }

    fn ai_mark_card(&self, card: &Card, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = crate::theme::palette();
        let sm = crate::shell_style::ui_scale().sm;
        let mut body = div().flex().flex_col().gap(px(space::S2));
        let mut actions = div().flex().items_center().gap(px(space::S2));
        let (anchor, mark, follow_up) = match &card.kind {
            CardKind::New(anchor, _) => (anchor, None, false),
            CardKind::Existing { id, follow_up } => {
                let mark = self.ai_marks.record(id)?;
                (&mark.anchor, Some(mark), *follow_up)
            }
        };
        body = body.child(div().flex_none().border_l_2()
            .border_color(p.accent).pl(px(space::S2)).pr(px(space::S2)).py(px(space::S1))
            .rounded(px(radius::SM)).bg(p.bg)
            .max_h(px(sm.line_height * 3.0 + space::S2)).overflow_hidden()
            .text_size(px(sm.size)).line_height(px(sm.line_height)).text_color(p.muted)
            .child(anchor.quote.clone()));
        if let Some(mark) = mark {
            if self.ai_marks.lost.contains(&mark.id) {
                body = body.child(lost_line("ai-mark-card-lost"));
            }
            for (owner, text) in &mark.earlier {
                body = body.child(turn(*owner, text.clone()));
            }
            if mark.state == State::Replied {
                body = body.child(turn(true, mark.text.clone()))
                    .children(mark.answer.clone().map(|text| turn(false, text)));
                if !follow_up {
                    let follow = keys::apply_outer_focus(
                        mark_button("ai-mark-follow-up", t("追问…"), keys::BarBtnTone::Primary)
                            .tooltip(Tooltip::text(t("接着问；之前的问答会一起交给 AI")))
                            .on_click(cx.listener(|s, _, w, cx| s.ai_follow_up(w, cx))),
                        self.ai_marks_card_btn_focused(CardFocus::FollowUp),
                    );
                    let done = keys::apply_outer_focus(
                        remove_button(mark, t("完成"), t("看完了，去掉这条标记"), keys::BarBtnTone::Secondary, cx),
                        self.ai_marks_card_btn_focused(CardFocus::Remove),
                    );
                    actions = actions.child(follow).child(done);
                }
            } else {
                if mark.state == State::Background {
                    body = body.child(div().child(mark.text.clone()));
                }
                let del = keys::apply_outer_focus(
                    remove_button(mark, t("删除"), t("删除这条标记"), keys::BarBtnTone::DangerSecondary, cx),
                    self.ai_marks_card_btn_focused(CardFocus::Remove),
                );
                actions = actions.child(del);
            }
        }
        if let Some(input) = card.input.clone().filter(|_| mark.is_none_or(|m| {
            matches!(m.state, State::Open | State::Proposed) || (m.state == State::Replied && follow_up)
        })) {
            let label = match (mark, follow_up) {
                (None, _) => t("保存标记"),
                (_, true) => t("交给 AI"),
                _ => t("保存"),
            };
            let save = mark_button("ai-mark-save", label, keys::BarBtnTone::Primary)
                .on_click(cx.listener(|s, _, w, cx| s.save_ai_mark(w, cx)));
            body = body.child(div().flex_none().child(input));
            actions = div().flex().items_center().gap(px(space::S2)).child(save).child(actions);
        }
        if let Some(mark) = mark.filter(|m| m.state != State::Replied) {
            body = body.child(div().text_size(px(sm.size)).line_height(px(sm.line_height))
                .text_color(p.muted).child(status(mark.state)));
        }
        let close = keys::apply_outer_focus(
            close_button(cx),
            self.ai_marks_card_btn_focused(CardFocus::Close),
        );
        Some(body.child(actions.child(div().flex_1()).child(close)).into_any_element())
    }

    pub(crate) fn proposals_button(&self, cx: &App) -> Option<AnyElement> {
        self.ai_marks.proposals.read(cx).render_topbar_button(self, cx)
    }

    pub(crate) fn close_proposals_menu(&mut self, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.ai_marks.proposals.read(cx).is_menu_open();
        self.ai_marks.proposals.update(cx, |p, cx| p.set_menu_open(false, cx));
        if was_open && restore {
            self.restore_focus(window, cx);
        }
    }

    pub(crate) fn toggle_proposals_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.ai_marks.proposals.read(cx).is_menu_open();
        if open {
            self.close_proposals_menu(true, window, cx);
        } else if !self.has_l3_modal(cx) {
            self.close_tree_menu(false, window, cx);
            self.close_tab_menu(false, window, cx);
            self.close_ai_marks(false, window, cx);
            let menu_focus = self.ai_marks.proposals.update(cx, |p, cx| {
                p.set_menu_open(true, cx);
                p.refresh(cx);
                p.menu_focus_handle()
            });
            window.focus(&menu_focus, cx);
        }
    }

    pub(crate) fn render_proposals_overlay(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.has_l3_modal(cx) {
            self.ai_marks.proposals.update(cx, |p, cx| {
                p.set_menu_open(false, cx);
                p.close_popups(cx);
            });
            return None;
        }
        self.ai_marks.proposals.read(cx).render_overlay(self, window, cx)
    }

    pub(crate) fn has_proposal_bar(&self, cx: &App) -> bool {
        let Some(tab) = self.marked_tab() else {
            return false;
        };
        let Some(tab_id) = tab.editor_id() else {
            return false;
        };
        let path = (!tab.untitled).then_some(tab.path.as_path());
        self.ai_marks
            .proposals
            .read(cx)
            .has_bar_for_tab(tab_id, path)
    }

    pub(crate) fn proposal_bar(
        &self,
        insets: crate::shell_style::ChromeInsets,
        cx: &App,
    ) -> Option<AnyElement> {
        let tab = self.marked_tab()?;
        let ed_ent = tab.editor()?;
        let tab_id = ed_ent.entity_id();
        let path = (!tab.untitled).then_some(tab.path.as_path());
        let props = self.ai_marks.proposals.read(cx);
        if !props.has_bar_for_tab(tab_id, path) {
            return None;
        }
        props.render_bar(tab_id, path, ed_ent.read(cx), insets, cx)
    }

    pub(crate) fn open_proposal_by_id(&mut self, id: &str, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prop) = self
            .ai_marks
            .proposals
            .read(cx)
            .list()
            .iter()
            .find(|p| p.id == id)
            .cloned()
        else {
            return;
        };
        if disposition == OpenDisposition::NewTab && prop.kind != proposals::ProposalKind::Edit {
            return;
        }
        self.ai_marks.proposals.update(cx, |p, cx| p.set_menu_open(false, cx));
        match prop.kind {
            proposals::ProposalKind::Edit => {
                self.follow_link(OpenTarget::note(&prop.file), disposition, Opener::Elsewhere, window, cx);
                if let Some(tab) = self.marked_tab()
                    && !tab.untitled
                    && same_note(&tab.path, &prop.file)
                    && let Some(tab_id) = tab.editor_id()
                {
                    self.ai_marks
                        .proposals
                        .update(cx, |p, cx| p.select_for_tab(tab_id, prop.id.clone(), cx));
                    self.enter_proposal_review(&prop.id, window, cx);
                }
            }
            proposals::ProposalKind::Note => {
                let existing = self.ai_marks.proposals.read(cx).note_tab_for(&prop.id);
                if let Some(tid) = existing
                    && let Some(ix) = self.index_of(tid)
                {
                    self.activate(ix, window, cx);
                } else {
                    let synth = std::env::temp_dir()
                        .join("marklore-proposal-preview")
                        .join(&prop.id)
                        .join(&prop.name);
                    let lib_root = self.library_root_for(&prop.file).map(Path::to_path_buf);
                    let ed = self.make_editor(synth.clone(), String::new(), lib_root, cx);
                    let tid = ed.entity_id();
                    let ix = self.insert_tab(synth, ed, true, cx);
                    self.activate(ix, window, cx);
                    let pid = prop.id.clone();
                    self.ai_marks
                        .proposals
                        .update(cx, |p, cx| p.register_note_tab(tid, pid, cx));
                }
                self.enter_proposal_review(&prop.id, window, cx);
            }
        }
    }

    /// Whether the note open in this editor shows a proposal's review in place of its text.
    pub(crate) fn is_reviewing(&self, editor: gpui::EntityId, cx: &App) -> bool {
        self.ai_marks.proposals.read(cx).is_reviewing(editor)
    }

    /// The rows of an open review take a changed text size.
    pub(crate) fn remeasure_open_review(&self, cx: &App) {
        self.ai_marks.proposals.read(cx).remeasure_active_list();
    }

    pub(crate) fn remeasure_review_if_active(&self, tab_id: gpui::EntityId, cx: &mut Context<Self>) {
        let props = self.ai_marks.proposals.read(cx);
        if props.is_reviewing(tab_id) {
            props.remeasure_active_list();
            cx.notify();
        }
    }

    pub(crate) fn switch_review_proposal(
        &mut self,
        delta: isize,
        keep_bar_focus: Option<keys::ReviewFocus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.marked_tab().and_then(crate::tabs::Tab::editor_id) else { return };
        // The switch ends the review of the proposal shown so far.
        let reviewing = self.is_reviewing(tab_id, cx);
        self.switch_proposal(delta, cx);
        if !reviewing {
            return;
        }
        let Some(tab) = self.marked_tab() else { return };
        let path = (!tab.untitled).then_some(tab.path.as_path());
        let Some(pid) = self.ai_marks.proposals.read(cx).chosen_for_tab(tab_id, path).map(|p| p.id.clone()) else {
            return;
        };
        self.enter_proposal_review(&pid, window, cx);
        if keep_bar_focus.is_some() {
            self.ai_marks.proposals.update(cx, |p, cx| p.set_bar_focus(keep_bar_focus, cx));
        }
    }

    pub(crate) fn switch_proposal(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(tab) = self.marked_tab() else {
            return;
        };
        let Some(tab_id) = tab.editor_id() else {
            return;
        };
        let path = (!tab.untitled).then_some(tab.path.as_path());
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.switch_tab_proposal(tab_id, path, delta, cx));
    }

    pub(crate) fn enter_proposal_review(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.marked_tab() else {
            return;
        };
        let Some(editor) = tab.editor().cloned() else {
            return;
        };
        let tab_id = editor.entity_id();
        let path = (!tab.untitled).then_some(tab.path.as_path());
        if editor.read(cx).modes.is_source() && !editor.read(cx).is_diff() {
            editor.update(cx, |ed, cx| ed.set_mode(crate::modes::Mode::Read, window, cx));
        }
        let (text, anchor, look) = {
            let ed = editor.read(cx);
            (ed.note_text(), ed.nav_anchor(None), review::RowLook::of(ed))
        };
        let focus = self.ai_marks.proposals.update(cx, |p, cx| {
            p.enter_review(tab_id, path, &text, Some(anchor), look, id, cx)
        });
        if let Some(focus) = focus {
            window.focus(&focus, cx);
            self.sync_ai_marks(cx);
        }
    }

    pub(crate) fn leave_proposal_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left = self.ai_marks.proposals.update(cx, |p, cx| p.leave_review(cx));
        if let Some((tab_id, anchor)) = left {
            if let Some(tab) = self.tabs.iter().find(|t| t.editor_id() == Some(tab_id))
                && let Some(anchor) = anchor
                && let Some(ed) = tab.editor().cloned()
            {
                ed.update(cx, |e, cx| e.restore_nav_anchor(&anchor, window, cx));
            }
            if self.editor().is_some_and(|e| e.entity_id() == tab_id) {
                self.restore_focus(window, cx);
                self.sync_ai_marks(cx);
            }
        }
    }

    /// Ends the review shown in the tab `tab_id` when its note no longer holds
    /// the text the proposal changes. The bar then offers to close the
    /// proposal; the decisions made so far are kept, and so is the focus when
    /// it was outside the review.
    pub(crate) fn end_outdated_review(&mut self, tab_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.tabs.iter().find(|t| t.editor_id() == Some(tab_id)).and_then(|t| t.editor()) else {
            return;
        };
        let proposals = self.ai_marks.proposals.read(cx);
        if !proposals.is_reviewing(tab_id) || proposals.review_fits(&ed.read(cx).note_text()) {
            return;
        }
        let elsewhere = window.focused(cx).filter(|focus| !proposals.review_holds(focus, cx));
        self.leave_proposal_review(window, cx);
        if let Some(focus) = elsewhere {
            window.focus(&focus, cx);
        }
    }

    pub(crate) fn drop_proposal_tab(&mut self, tab_id: EntityId, cx: &mut Context<Self>) {
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.drop_tab(tab_id, cx));
    }

    pub(crate) fn proposal_review_pane(
        &self,
        ed: &gpui::Entity<Editor>,
        cx: &App,
    ) -> Option<AnyElement> {
        self.ai_marks
            .proposals
            .read(cx)
            .render_review_pane(&self.ai_marks.proposals, ed, cx)
    }

    pub(crate) fn set_proposal_look(
        &mut self,
        render: Option<proposals::RenderKind>,
        scope: Option<proposals::ScopeKind>,
        cx: &mut Context<Self>,
    ) {
        let Some(look) = self.editor().map(|e| review::RowLook::of(e.read(cx))) else {
            return;
        };
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.set_look(render, scope, look, cx));
    }

    pub(crate) fn go_proposal_change(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.go_change(delta, cx));
    }

    pub(crate) fn go_to_proposal_change(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.go_to_change(ix, cx));
    }

    pub(crate) fn escape_proposal_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_proposals_popups(cx) {
            if let Some(focus) = self.ai_marks.proposals.read(cx).active_focus() {
                window.focus(&focus, cx);
            }
            return;
        }
        self.leave_proposal_review(window, cx);
    }

    pub(crate) fn close_proposals_popups(&mut self, cx: &mut Context<Self>) -> bool {
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.close_popups(cx))
    }

    pub(crate) fn toggle_proposal_reject_menu(
        &mut self,
        scope: review::RejectScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.toggle_reject_menu(scope, cx));
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
    }

    pub(crate) fn scroll_proposal_review(&mut self, dir: ReviewScrollDir, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_marks.proposals.update(cx, |p, cx| p.scroll_review(dir, window, cx));
    }

    pub(crate) fn tab_proposal_review(&mut self, backward: bool, cx: &mut Context<Self>) {
        let multi = self.marked_tab().is_some_and(|tab| {
            let Some(tid) = tab.editor_id() else { return false };
            let path = (!tab.untitled).then_some(tab.path.as_path());
            self.ai_marks.proposals.read(cx).for_tab(tid, path).len() > 1
        });
        self.ai_marks.proposals.update(cx, |p, cx| p.tab_review_bar(backward, multi, cx));
    }

    pub(crate) fn activate_proposal_review_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.ai_marks.proposals.read(cx).active_bar_focus() else { return };
        use keys::ReviewFocus;
        match focus {
            ReviewFocus::PrevProposal => self.switch_review_proposal(-1, Some(ReviewFocus::PrevProposal), window, cx),
            ReviewFocus::NextProposal => self.switch_review_proposal(1, Some(ReviewFocus::NextProposal), window, cx),
            ReviewFocus::ExitReview => self.leave_proposal_review(window, cx),
            ReviewFocus::LookRendered => self.set_proposal_look(Some(proposals::RenderKind::Rendered), None, cx),
            ReviewFocus::LookSource => self.set_proposal_look(Some(proposals::RenderKind::Source), None, cx),
            ReviewFocus::ScopeFull => self.set_proposal_look(None, Some(proposals::ScopeKind::Full), cx),
            ReviewFocus::ScopeChanges => self.set_proposal_look(None, Some(proposals::ScopeKind::Changes), cx),
            ReviewFocus::PrevChange => self.go_proposal_change(-1, cx),
            ReviewFocus::NextChange => self.go_proposal_change(1, cx),
            ReviewFocus::AcceptOne => self.decide_proposal_one(marklore_ai::review::Verdict::Accept, None, false, window, cx),
            ReviewFocus::RejectOne => self.decide_proposal_one(marklore_ai::review::Verdict::Reject, None, false, window, cx),
            ReviewFocus::RejectOneMore => self.toggle_proposal_reject_menu(review::RejectScope::One, window, cx),
            ReviewFocus::AcceptAll => self.decide_proposal_all(marklore_ai::review::Verdict::Accept, None, window, cx),
            ReviewFocus::RejectAll => self.decide_proposal_all(marklore_ai::review::Verdict::Reject, None, window, cx),
            ReviewFocus::RejectAllMore => self.toggle_proposal_reject_menu(review::RejectScope::All, window, cx),
        }
    }

    pub(crate) fn move_proposals_menu(&mut self, delta: isize, jump_edge: Option<bool>, cx: &mut Context<Self>) {
        self.ai_marks.proposals.update(cx, |p, cx| p.move_menu(delta, jump_edge, cx));
    }

    pub(crate) fn confirm_proposals_menu(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.ai_marks.proposals.read(cx).selected_menu_proposal_id() {
            self.open_proposal_by_id(&id, disposition, window, cx);
        }
    }

    pub(crate) fn move_proposal_reject_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.ai_marks.proposals.update(cx, |p, cx| p.move_reject_menu(delta, cx));
    }

    pub(crate) fn confirm_proposal_reject_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = self.ai_marks.proposals.read(cx).selected_reject_choice();
        let Some((scope, with_reason)) = choice else { return };
        if with_reason {
            self.open_proposal_reason(scope, window, cx);
        } else {
            self.close_proposals_popups(cx);
            if let Some(focus) = self.ai_marks.proposals.read(cx).active_focus() {
                window.focus(&focus, cx);
            }
            match scope {
                review::RejectScope::One => self.decide_proposal_one(marklore_ai::review::Verdict::Reject, None, false, window, cx),
                review::RejectScope::All => self.decide_proposal_all(marklore_ai::review::Verdict::Reject, None, window, cx),
            }
        }
    }

    pub(crate) fn open_proposal_reason(
        &mut self,
        scope: review::RejectScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.open_reason_popup(scope, cx));
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
    }

    pub(crate) fn submit_proposal_reason(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((scope, text)) = self
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.take_reason_submit(cx))
        else {
            return;
        };
        if let Some(focus) = self.ai_marks.proposals.read(cx).active_focus() {
            window.focus(&focus, cx);
        }
        match scope {
            review::RejectScope::One => {
                self.decide_proposal_one(marklore_ai::review::Verdict::Reject, Some(text), true, window, cx);
            }
            review::RejectScope::All => {
                self.decide_proposal_all(marklore_ai::review::Verdict::Reject, Some(text), window, cx);
            }
        }
    }

    pub(crate) fn cancel_proposal_reason(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.cancel_reason(cx));
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        } else {
            self.restore_focus(window, cx);
        }
    }

    pub(crate) fn decide_proposal_one(
        &mut self,
        verdict: marklore_ai::review::Verdict,
        reason: Option<String>,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done_id = self
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.stage_one(verdict, reason, keep, cx));
        if let Some(pid) = done_id {
            self.finish_proposal_edit(pid, window, cx);
        }
    }

    pub(crate) fn close_withdrawn_proposal_tabs(
        &mut self,
        tab_ids: &[EntityId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for &tid in tab_ids {
            if let Some(ix) = self.index_of(tid) {
                let clean = {
                    let tab = &self.tabs[ix];
                    tab.untitled
                        && !tab.dirty
                        && tab.editor().is_some_and(|e| e.read(cx).note_text().is_empty())
                };
                if clean {
                    self.remove(ix, window, cx);
                }
            }
        }
    }

    pub(crate) fn decide_proposal_all(
        &mut self,
        verdict: marklore_ai::review::Verdict,
        note: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = self.ai_marks.proposals.update(cx, |p, cx| {
            p.stage_all(verdict, note, cx)
                .and_then(|pid| p.proposal(&pid).map(|prop| (pid, prop.kind)))
        });
        match done {
            Some((pid, proposals::ProposalKind::Edit)) => {
                self.finish_proposal_edit(pid, window, cx);
            }
            Some((pid, proposals::ProposalKind::Note)) => {
                self.finish_proposal_note(pid, window, cx);
            }
            None => {}
        }
    }

    fn finish_proposal_note(&mut self, pid: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.proposals.read(cx).busy() {
            return;
        }
        let (prop, verdict, owner_note, store) = {
            let p = self.ai_marks.proposals.read(cx);
            let Some(prop) = p.proposal(&pid).cloned() else {
                return;
            };
            let verdict = p
                .note_decision(&pid)
                .unwrap_or(marklore_ai::review::Verdict::Reject);
            let owner_note = p.note_owner_note(&pid).map(str::to_owned);
            (prop, verdict, owner_note, p.store())
        };
        if prop.kind != proposals::ProposalKind::Note {
            return;
        }
        self.ai_marks.proposals.update(cx, |p, cx| p.set_busy(true, cx));

        if verdict == marklore_ai::review::Verdict::Accept {
            let backups_dir = crate::backups_dir();
            let text = prop.text.clone();
            let note_name = prop.name.clone();
            let pid_bg = pid.clone();
            // The note write takes the tree write queue's turn, and goes
            // where the store has the note then (a queued move may have
            // moved its folder); the tab opens on that same path.
            let write = move |roots: Vec<PathBuf>| {
                let result = (|| -> Result<PathBuf, String> {
                    let dest = proposal_file_now(&store, &pid_bg)?;
                    marklore_core::library::save_new_or_existing_note_with_identity(
                        root_for_dest(&roots, &dest).as_deref(),
                        &dest,
                        &text,
                        &backups_dir,
                        None,
                    )?;
                    marklore_ai::review::decide(
                        &store,
                        &pid_bg,
                        marklore_ai::review::Decision::Created,
                        marklore_ai::review::Feedback {
                            saved: true,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(dest)
                })();
                Box::new(move |shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>| match result {
                    Ok(file) => {
                        shell.leave_proposal_review(window, cx);
                        let temp_id = shell.ai_marks.proposals.update(cx, |p, cx| {
                            let tid = p.unregister_note_tab_by_proposal(&pid, cx);
                            p.finish_forget(&pid, cx);
                            tid
                        });
                        shell.open_note_link(file, None, window, cx);
                        if let Some(tid) = temp_id {
                            shell.close_withdrawn_proposal_tabs(&[tid], window, cx);
                        }
                        shell.follow_disk(cx);
                        shell.show_toast(tf!("已创建《{note_name}》", note_name => note_name), false, cx);
                        shell.refresh_ai_marks(window, cx);
                    }
                    Err(e) => {
                        shell
                            .ai_marks
                            .proposals
                            .update(cx, |p, cx| p.set_busy(false, cx));
                        shell.show_toast(tf!("创建笔记失败：{}", e), false, cx);
                        shell.refresh_ai_marks(window, cx);
                    }
                }) as crate::treedialogs::ShellApply
            };
            self.enqueue_tree_op(
                crate::treedialogs::TreeOpJob::AiWrite { write: Box::new(write) },
                window,
                cx,
            );
        } else {
            let pid_bg = pid.clone();
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        marklore_ai::review::decide(
                            &store,
                            &pid_bg,
                            marklore_ai::review::Decision::Reject,
                            marklore_ai::review::Feedback {
                                owner_note: owner_note.as_deref(),
                                ..Default::default()
                            },
                        )
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    shell.leave_proposal_review(window, cx);
                    let temp_id = shell.ai_marks.proposals.update(cx, |p, cx| {
                        let tid = p.unregister_note_tab_by_proposal(&pid, cx);
                        p.finish_forget(&pid, cx);
                        tid
                    });
                    if let Some(tid) = temp_id {
                        shell.close_withdrawn_proposal_tabs(&[tid], window, cx);
                    }
                    match result {
                        Ok(_) => {
                            shell.show_toast(t("已拒绝这条提议"), false, cx);
                            shell.refresh_ai_marks(window, cx);
                        }
                        Err(e) => {
                            shell.show_toast(tf!("提交审阅结果失败：{}", e), false, cx);
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn finish_proposal_edit(&mut self, pid: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_marks.proposals.read(cx).busy() {
            return;
        }
        let Some(prop) = self.ai_marks.proposals.read(cx).proposal(&pid).cloned() else {
            return;
        };
        if prop.kind != proposals::ProposalKind::Edit {
            return;
        }
        let Some(tab_id) = self.ai_marks.proposals.read(cx).active_tab_id() else {
            return;
        };
        let Some(ed) = self
            .tabs
            .iter()
            .find(|t| t.editor_id() == Some(tab_id))
            .and_then(|t| t.editor().cloned())
        else {
            return;
        };
        let (before_exact, own) = {
            let e = ed.read(cx);
            (e.note_text(), e.has_changes())
        };
        let plan = match self.ai_marks.proposals.read(cx).plan_finish_for(&before_exact, &prop) {
            Ok(plan) => plan,
            Err(_) => {
                cx.notify();
                return;
            }
        };

        self.ai_marks.proposals.update(cx, |p, cx| p.set_busy(true, cx));

        let store = self.ai_marks.proposals.read(cx).store();
        let verdicts = plan.verdicts;
        let reasons = plan.reasons;
        let owner_note = plan.owner_note;
        let accepted = plan.accepted_count;
        let rejected = plan.rejected_count;

        if accepted == 0 {
            self.leave_proposal_review(window, cx);
            cx.spawn_in(window, async move |this, cx| {
                commit_proposal_edit_decision(
                    &this,
                    store,
                    pid,
                    verdicts,
                    reasons,
                    owner_note,
                    true,
                    before_exact,
                    t("已拒绝这条提议").to_string(),
                    cx,
                )
                .await;
            })
            .detach();
            return;
        }

        let after_raw = plan.after_raw;
        // Everything is checked again when the tree write queue's turn comes:
        // the proposal's access and note (a queued move may have moved it),
        // then the editor (still open on that note with the reviewed text).
        // The edit, its save and the review decision then run together.
        let write = move || {
            let file_now = proposal_file_now(&store, &pid);
            Box::new(move |shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>| {
                let file_now = match file_now {
                    Ok(f) => f,
                    Err(err) => {
                        shell.leave_proposal_review(window, cx);
                        shell.ai_marks.proposals.update(cx, |p, cx| p.finish_forget(&pid, cx));
                        shell.show_toast(tf!("无法应用提议：{}", err), false, cx);
                        shell.refresh_ai_marks(window, cx);
                        return None;
                    }
                };
                let open = shell.tabs.iter().any(|t| t.editor_id() == Some(tab_id));
                let fits = {
                    let e = ed.read(cx);
                    accepted_edit_fits(open, &e.file, &file_now, &e.note_text(), &before_exact)
                };
                if !fits {
                    shell.ai_marks.proposals.update(cx, |p, cx| p.set_busy(false, cx));
                    shell.show_toast(t("笔记已变化，请重试"), false, cx);
                    return None;
                }
                shell.leave_proposal_review(window, cx);
                ed.update(cx, |e, cx| e.apply_proposal_text(after_raw, cx));
                let then: crate::treedialogs::SaveReport = Box::new(move |outcome, window, cx| {
                    let saved = outcome == crate::treedialogs::SaveOutcome::Written;
                    let toast_msg = proposal_edit_toast(outcome, own, accepted, rejected);
                    cx.spawn_in(window, async move |this, cx| {
                        commit_proposal_edit_decision(
                            &this,
                            store,
                            pid,
                            verdicts,
                            reasons,
                            owner_note,
                            saved,
                            before_exact,
                            toast_msg,
                            cx,
                        )
                        .await;
                    })
                    .detach();
                });
                if own {
                    // Unsaved changes of the owner's: the edit joins them as
                    // a draft, nothing is saved.
                    then(crate::treedialogs::SaveOutcome::Failed, window, cx);
                    return None;
                }
                Some(then)
            }) as crate::treedialogs::AiEditApply
        };
        self.enqueue_tree_op(
            crate::treedialogs::TreeOpJob::AiAcceptEdit { editor_id: tab_id, write: Box::new(write) },
            window,
            cx,
        );
    }

    pub(crate) fn dismiss_stale_proposal(
        &mut self,
        id: &str,
        err: marklore_ai::edits::EditError,
        edit_ix: usize,
        cx: &mut Context<Self>,
    ) {
        self.ai_marks
            .proposals
            .update(cx, |p, cx| p.dismiss_stale(id, err, edit_ix, cx));
    }

    fn ai_marks_run_row(&self, run: &marks::RunSummary, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette();
        let sm = crate::shell_style::ui_scale().sm;
        let id = run.id.clone();
        let line = run_line_text(run);
        let box_el = div()
            .flex()
            .flex_col()
            .gap(px(space::S2))
            .p(px(space::S2))
            .rounded(px(radius::SM))
            .bg(p.bg);
        if run.status == marks::RunStatus::Running {
            let stop_disabled = self.ai_marks.run_busy;
            let stop_btn = keys::apply_outer_focus(
                keys::bar_btn_styled("ai-run-stop", t("停止"), keys::BarBtnTone::Secondary, crate::shell_style::ui_scale().row_h, stop_disabled, false)
                    .when(!stop_disabled, |d| {
                        d.on_click(cx.listener(move |s, _, w, cx| s.stop_ai_run(id.clone(), w, cx)))
                    }),
                !stop_disabled && self.ai_marks.panel_focus == Some(PanelFocus::RunStop),
            );
            box_el
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.ink)
                        .child(line),
                )
                .child(div().flex().items_center().gap(px(space::S1)).child(stop_btn))
        } else {
            let dismiss_disabled = self.ai_marks.run_busy;
            let dismiss_btn = keys::apply_outer_focus(
                icon_button("ai-run-dismiss", t("收起")).when(!dismiss_disabled, |d| {
                    d.on_click(cx.listener(move |s, _, w, cx| {
                        s.dismiss_ai_run(id.clone(), w, cx)
                    }))
                }),
                !dismiss_disabled && self.ai_marks.panel_focus == Some(PanelFocus::RunDismiss),
            );
            box_el
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_size(px(sm.size))
                                .line_height(px(sm.line_height))
                                .text_color(if run.status == marks::RunStatus::Failed {
                                    p.danger
                                } else {
                                    p.ink
                                })
                                .child(line),
                        )
                        .child(dismiss_btn),
                )
                .when_some(
                    run.result
                        .as_ref()
                        .filter(|_| run.status == marks::RunStatus::Done),
                    |d, result| {
                        d.child(
                            div()
                                .min_w_0()
                                .text_size(px(sm.size))
                                .line_height(px(sm.line_height))
                                .text_color(p.muted)
                                .child(result.clone()),
                        )
                    },
                )
        }
    }

    fn ai_marks_panel_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = crate::theme::palette();
        let xs = crate::shell_style::ui_scale().xs;
        let sm = crate::shell_style::ui_scale().sm;
        let md = crate::shell_style::ui_scale().md;
        let mut items: Vec<AnyElement> = Vec::new();
        let mut child_ix: HashMap<PanelFocus, usize> = HashMap::new();
        let close = keys::apply_outer_focus(
            close_button(cx),
            self.ai_marks.panel_focus == Some(PanelFocus::Close),
        );
        child_ix.insert(PanelFocus::Close, items.len());
        items.push(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .pb(px(space::S1))
                .border_b_1()
                .border_color(p.line)
                .child(div().font_weight(md.weight_strong).child(t("标记")))
                .child(close)
                .into_any_element(),
        );
        if let Some(run) = &self.ai_marks.run {
            let ix = items.len();
            if run.status == marks::RunStatus::Running {
                child_ix.insert(PanelFocus::RunStop, ix);
            } else {
                child_ix.insert(PanelFocus::RunDismiss, ix);
            }
            items.push(self.ai_marks_run_row(run, cx).flex_none().into_any_element());
        }
        if self.ai_marks.records.is_empty() {
            items.push(
                div()
                    .flex_none()
                    .text_color(p.muted)
                    .text_size(px(sm.size))
                    .child(t("选中文字，右键“标记给 AI…”，写下想让 AI 做什么。可以在多篇笔记里标多处。"))
                    .into_any_element(),
            );
        }
        let mut groups: Vec<(&Path, Vec<&Mark>)> = Vec::new();
        for mark in &self.ai_marks.records {
            if let Some((_, marks)) = groups.iter_mut().find(|(p, _)| same_note(p, &mark.file)) {
                marks.push(mark);
            } else {
                groups.push((&mark.file, vec![mark]));
            }
        }
        for (file, marks) in groups {
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let key = format!("ai-marks-note:{}", file.display());
            let (peek, peek_open) = (!self.ai_marks.missing.contains(file))
                .then(|| self.marks_note_peek(cx.entity_id(), &key, file, &self.ai_marks.bounds, cx))
                .flatten()
                .map_or((None, false), |(row, open)| (Some(row), open));
            items.push(
                div()
                    .id(SharedString::from(key))
                    .debug_selector(|| format!("ai-marks-note:{name}"))
                    .relative()
                    .flex_none()
                    .rounded(px(radius::SM))
                    .when(peek_open, |d| d.bg(p.hover))
                    .when_some(peek, |d, row| row.follow(d))
                    .pt(px(space::S1))
                    .px(px(space::S1))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.muted)
                    .child(name)
                    .into_any_element(),
            );
            for mark in marks {
                let id = mark.id.clone();
                let delete = id.clone();
                let mark_focused = self.ai_marks.panel_focus.as_ref() == Some(&PanelFocus::Mark(id.clone()));
                let remove_focused = self.ai_marks.panel_focus.as_ref() == Some(&PanelFocus::RemoveMark(id.clone()));
                let go = div()
                    .id(SharedString::from(format!("ai-mark-go:{id}")))
                    .relative()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(space::INSET_HAIR))
                    .px(px(space::S2))
                    .py(px(space::S2))
                    .rounded(px(radius::SM))
                    .cursor_pointer()
                    .when(mark_focused, |d| d.bg(p.hover).child(keys::row_focus_ring_el()))
                    .hover(|s| s.bg(p.hover))
                    .active(|s| s.bg(p.pressed))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .map(|d| {
                        let open = cx.listener(move |s, ev: &gpui::ClickEvent, w, cx| s.reveal_ai_mark(&id, OpenDisposition::of_click(ev), w, cx));
                        on_open_click(d, open)
                    })
                    .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis()
                        .text_size(px(sm.size)).line_height(px(sm.line_height)).text_color(p.muted).child(one_line(&mark.anchor.quote, 60)))
                    .when(self.ai_marks.lost.contains(&mark.id), |d| d.child(lost_line("ai-mark-row-lost")))
                    .child(div().overflow_hidden().max_h(px(md.line_height * 2.0)).child(mark.text.clone()))
                    .when(mark.state != State::Open, |d| d.child(
                        div().text_size(px(sm.size)).line_height(px(sm.line_height)).text_color(if mark.state == State::Replied { p.accent } else { p.muted })
                            .child(if mark.state == State::Replied {
                                format!("{}{}", t("AI："), one_line(mark.answer.as_deref().unwrap_or_default(), 120))
                            } else {
                                status(mark.state).into()
                            }),
                    ));
                let remove = keys::apply_outer_focus(
                    compact_icon_button(SharedString::from(format!("ai-mark-remove:{delete}")), t("删除这条标记"))
                        .on_click(cx.listener(move |s, _, w, cx| s.remove_ai_mark(&delete, w, cx))),
                    remove_focused,
                );
                let row_ix = items.len();
                child_ix.insert(PanelFocus::Mark(mark.id.clone()), row_ix);
                child_ix.insert(PanelFocus::RemoveMark(mark.id.clone()), row_ix);
                items.push(
                    div()
                        .flex_none()
                        .flex()
                        .items_start()
                        .gap(px(space::S1))
                        .child(go)
                        .child(remove)
                        .into_any_element(),
                );
            }
        }
        let waiting = self.ai_marks.count();
        if waiting > 0 {
            let disabled = self.ai_marks.run_busy
                || self.ai_marks.run.as_ref().is_some_and(|r| r.status == marks::RunStatus::Running);
            let ask_btn = keys::apply_outer_focus(
                mark_button("ai-marks-ask", t(ASK), keys::BarBtnTone::Secondary)
                    .tooltip(Tooltip::text(t("复制这句话")))
                    .on_click(cx.listener(|s, _, _, cx| s.copy_ai_ask(cx))),
                self.ai_marks.panel_focus == Some(PanelFocus::CopyAsk),
            );
            let ask_row = div()
                .flex()
                .flex_wrap()
                .gap(px(space::S2))
                .items_center()
                .text_color(p.muted)
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .child(t("在你的 AI 对话里说："))
                .child(ask_btn);
            let start_btn = keys::apply_outer_focus(
                keys::bar_btn_styled(
                    "ai-run-start",
                    tf!("交给后台 AI（{waiting} 条）", waiting => waiting),
                    keys::BarBtnTone::Primary,
                    crate::shell_style::ui_scale().row_h,
                    disabled,
                    false,
                )
                .tooltip(Tooltip::text(
                    t("Claude Code 在后台处理这些标记，结果作为提议等你审阅；会用到你的 Claude 用量"),
                ))
                .when(!disabled, |d| {
                    d.on_click(cx.listener(|s, _, w, cx| s.start_ai_run(w, cx)))
                }),
                !disabled && self.ai_marks.panel_focus == Some(PanelFocus::StartRun),
            );
            let send_row = div().flex().items_center().gap(px(space::S2)).child(start_btn);
            let footer_ix = items.len();
            child_ix.insert(PanelFocus::CopyAsk, footer_ix);
            child_ix.insert(PanelFocus::StartRun, footer_ix);
            items.push(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .mt(px(space::S1))
                    .pt(px(space::S2))
                    .border_t_1()
                    .border_color(p.line)
                    .child(ask_row)
                    .child(send_row)
                    .into_any_element(),
            );
        }
        *self.ai_marks.panel_child_ix.borrow_mut() = child_ix;
        items
    }
}

fn proposal_edit_toast(outcome: crate::treedialogs::SaveOutcome, own: bool, accepted: usize, rejected: usize) -> String {
    use crate::treedialogs::SaveOutcome;
    if outcome == SaveOutcome::Written {
        tf!("已接受 {accepted} 处并保存，拒绝 {rejected} 处", accepted => accepted, rejected => rejected)
    } else if own {
        tf!("已接受 {accepted} 处，写入草稿，按 Ctrl+S 保存", accepted => accepted)
    } else if outcome == SaveOutcome::Unchanged {
        tf!("已接受 {accepted} 处，拒绝 {rejected} 处，内容无变化，未保存", accepted => accepted, rejected => rejected)
    } else {
        t("已写入草稿，但未能保存").to_string()
    }
}

async fn commit_proposal_edit_decision(
    this: &WeakEntity<Shell>,
    store: Store,
    pid: String,
    verdicts: Vec<marklore_ai::review::Verdict>,
    reasons: Vec<Option<String>>,
    owner_note: Option<String>,
    saved: bool,
    mut before_copy: String,
    toast_msg: String,
    cx: &mut gpui::AsyncWindowContext,
) {
    let pid_bg = pid.clone();
    let result = cx
        .background_executor()
        .spawn(async move {
            let has_reasons = reasons.iter().any(Option::is_some);
            let reason_refs: Vec<Option<&str>> = reasons.iter().map(|r| r.as_deref()).collect();
            let feedback = marklore_ai::review::Feedback {
                reasons: has_reasons.then_some(&reason_refs),
                owner_note: owner_note.as_deref(),
                saved,
            };
            marklore_ai::review::decide(
                &store,
                &pid_bg,
                marklore_ai::review::Decision::Finished(&verdicts, Some(&mut before_copy)),
                feedback,
            )
        })
        .await;
    let _ = this.update_in(cx, |shell, window, cx| {
        shell
            .ai_marks
            .proposals
            .update(cx, |p, cx| p.finish_forget(&pid, cx));
        match result {
            Ok(val) if val["status"] == "failed" => {
                let err = val["error"].as_str().unwrap_or_else(|| t("未知错误"));
                shell.show_toast(tf!("提交审阅结果失败：{}", err), false, cx);
                shell.refresh_ai_marks(window, cx);
            }
            Ok(_) => {
                shell.show_toast(toast_msg, false, cx);
                shell.refresh_ai_marks(window, cx);
            }
            Err(e) => {
                shell.show_toast(tf!("提交审阅结果失败：{}", e), false, cx);
            }
        }
    });
}

impl EditorMarks {
    pub(crate) fn share_popup(&mut self, marks: &AiMarks) {
        self.popup = marks.bounds.clone();
    }
}

pub(crate) fn run_line_text(run: &marks::RunSummary) -> String {
    match run.status {
        marks::RunStatus::Running => t_plural(
            run.count,
            "后台 AI 正在处理 {} 条标记…",
            "A background AI is working on {} mark…",
            "A background AI is working on {} marks…",
        ),
        marks::RunStatus::Done => t_plural(
            run.proposals,
            "后台 AI 处理完了：提了 {} 条修改",
            "The background AI is done: {} proposal",
            "The background AI is done: {} proposals",
        ),
        marks::RunStatus::Stopped => t("后台 AI 已停止").to_owned(),
        marks::RunStatus::Failed => {
            tf!("后台 AI 没有完成：{}", run.error.as_deref().unwrap_or(""))
        }
    }
}

fn status(state: State) -> &'static str {
    match state {
        State::Open => t("等 AI 处理"),
        State::Proposed => t("AI 提了修改，等你审阅"),
        State::Background => t("后台 AI 正在处理"),
        State::Replied => t("AI 回复了"),
    }
}

/// Says that a mark's passage is gone from the note; its quote stays above.
fn lost_line(selector: &'static str) -> Div {
    let sm = crate::shell_style::ui_scale().sm;
    div().debug_selector(move || selector.into())
        .text_size(px(sm.size)).line_height(px(sm.line_height))
        .text_color(crate::theme::palette().danger)
        .child(t("笔记里找不到这段原文，可能已改写或删除"))
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &flat[..at]),
        None => flat,
    }
}

fn turn_text_and_highlight(prefix: &str, text: &str) -> (String, Range<usize>) {
    (format!("{prefix}{text}"), 0..prefix.len())
}

fn turn(owner: bool, text: String) -> Div {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    let prefix = if owner { t("你：") } else { t("AI：") };
    let (content, hl) = turn_text_and_highlight(prefix, &text);
    div().px(px(space::S2)).rounded(px(radius::SM))
        .when(owner, |d| d.py(px(space::S1)))
        .when(!owner, |d| d.bg(p.bg).py(px(space::S2)))
        .child(gpui::StyledText::new(content)
            .with_highlights([(hl, gpui::HighlightStyle {
                color: Some(if owner { p.muted } else { p.accent }),
                font_weight: Some(md.weight_strong),
                ..Default::default()
            })]))
}

fn mark_button(id: &'static str, label: impl Into<SharedString>, tone: keys::BarBtnTone) -> Stateful<Div> {
    keys::bar_btn_styled(id, label, tone, crate::shell_style::ui_scale().row_h, false, false)
}

fn icon_button(id: impl Into<gpui::ElementId>, title: &'static str) -> Stateful<Div> {
    let p = crate::theme::palette();
    icons::standard_icon_box(id, Icon::Close, p.muted)
        .tooltip(Tooltip::text(title))
        .hover(|s| s.bg(p.hover))
        .active(|s| s.bg(p.pressed))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn compact_icon_button(id: impl Into<gpui::ElementId>, title: &'static str) -> Stateful<Div> {
    let p = crate::theme::palette();
    icons::compact_icon_box(id, Icon::Close, p.muted)
        .tooltip(Tooltip::text(title))
        .hover(|s| s.bg(p.hover))
        .active(|s| s.bg(p.pressed))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn close_button(cx: &mut Context<Shell>) -> Stateful<Div> {
    icon_button("ai-marks-close", t("关闭"))
        .on_click(cx.listener(|s, _, w, cx| s.close_ai_marks(true, w, cx)))
}

/// A proposal's note as the store has it now (a queued move may have moved
/// it since the review opened), after checking the proposal may still be
/// applied there; a refusal is recorded as the proposal's failure.
fn proposal_file_now(store: &marklore_ai::store::Store, pid: &str) -> Result<PathBuf, String> {
    marklore_ai::review::check_proposal_access(store, pid).map_err(|err| {
        let msg = err.to_string();
        fail_proposal_access(store, pid, &msg);
        msg
    })
}

/// The library root holding `dest` (the innermost one), as the shell's
/// `library_root_for` finds it, for a destination known only when a queued
/// write runs.
pub(crate) fn root_for_dest(roots: &[PathBuf], dest: &Path) -> Option<PathBuf> {
    roots
        .iter()
        .filter(|root| {
            dest.starts_with(root) || cfg!(windows) && marklore_core::backlinks::is_within(root, dest)
        })
        .max_by_key(|p| p.as_os_str().len())
        .cloned()
}

/// Whether an accepted edit may still go into the editor when its queue
/// turn comes: the tab is open on the proposal's note (not closed, opened
/// elsewhere or saved as another file) and its text is the text reviewed.
fn accepted_edit_fits(
    open: bool,
    editor_file: &Path,
    proposal_file: &Path,
    editor_text: &str,
    reviewed_text: &str,
) -> bool {
    open && same_note(editor_file, proposal_file) && editor_text == reviewed_text
}

fn fail_proposal_access(store: &marklore_ai::store::Store, pid: &str, err: &str) {
    let _ = marklore_ai::review::decide(
        store,
        pid,
        marklore_ai::review::Decision::Failed(err),
        marklore_ai::review::Feedback::default(),
    );
}

fn remove_button(
    mark: &Mark,
    label: &'static str,
    title: &'static str,
    tone: keys::BarBtnTone,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let id = mark.id.clone();
    mark_button("ai-mark-delete", label, tone)
        .tooltip(Tooltip::text(title))
        .on_click(cx.listener(move |s, _, w, cx| s.remove_ai_mark(&id, w, cx)))
}

#[cfg(test)]
mod tests {
    use super::fail_proposal_access;
    use marklore_ai::review::{self, Author};
    use marklore_ai::store::Store;

    /// The accept toast is chosen from the queued save's result exactly as it
    /// was from the synchronous save.
    #[test]
    fn accepted_edit_toast_follows_the_queued_save_result() {
        use crate::treedialogs::SaveOutcome;
        use marklore_core::i18n::{t, tf};
        assert_eq!(
            super::proposal_edit_toast(SaveOutcome::Written, false, 2, 1),
            tf!("已接受 {accepted} 处并保存，拒绝 {rejected} 处", accepted => 2, rejected => 1)
        );
        assert_eq!(
            super::proposal_edit_toast(SaveOutcome::Failed, true, 3, 0),
            tf!("已接受 {accepted} 处，写入草稿，按 Ctrl+S 保存", accepted => 3)
        );
        assert_eq!(
            super::proposal_edit_toast(SaveOutcome::Unchanged, false, 2, 0),
            tf!("已接受 {accepted} 处，拒绝 {rejected} 处，内容无变化，未保存", accepted => 2, rejected => 0)
        );
        assert_eq!(super::proposal_edit_toast(SaveOutcome::Failed, false, 1, 0), t("已写入草稿，但未能保存"));
    }

    #[test]
    fn cancelling_ai_edits_end_accepted_and_unsaved() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Note.md");
        let original = "hello world\n";
        std::fs::write(&note, original).unwrap();
        let store = Store::new(dir.join("ai"));
        let author = Author { client: "test", session: Some("s1") };
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();

        let edits = vec![
            marklore_ai::edits::Edit { old_text: "hello ".into(), new_text: "hello".into() },
            marklore_ai::edits::Edit { old_text: "world".into(), new_text: " world".into() },
        ];
        let prepared = marklore_ai::edits::PreparedNote::new(original);
        let changes = prepared.locate(&edits).unwrap();
        assert_eq!(prepared.apply_unix(&changes), original);

        let prop = review::propose_edit(&store, author, "Notes/Note.md", "cancel", &edits, &[], None).unwrap();
        let pid = prop["id"].as_str().unwrap();
        let mut draft = original.to_string();
        let res = review::decide(
            &store,
            pid,
            review::Decision::Finished(&[review::Verdict::Accept, review::Verdict::Accept], Some(&mut draft)),
            review::Feedback { saved: false, ..review::Feedback::default() },
        )
        .unwrap();
        assert_eq!(res["status"], "accepted");
        assert_eq!(res["saved"], false);
        assert_eq!(draft, original);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An accepted new note's library root is the one holding where the note
    /// goes when its write runs (a queued move may have taken its folder to
    /// another library), the innermost when roots nest.
    #[test]
    fn new_note_root_follows_its_destination() {
        use std::path::{Path, PathBuf};
        let roots = vec![PathBuf::from("/lib/a"), PathBuf::from("/lib/b"), PathBuf::from("/lib/b/inner")];
        let root = |dest: &str| super::root_for_dest(&roots, Path::new(dest));
        assert_eq!(root("/lib/a/x/Note.md"), Some(PathBuf::from("/lib/a")));
        assert_eq!(root("/lib/b/x/Note.md"), Some(PathBuf::from("/lib/b")));
        assert_eq!(root("/lib/b/inner/Note.md"), Some(PathBuf::from("/lib/b/inner")));
        assert_eq!(root("/lib/bb/Note.md"), None);
        assert_eq!(root("/elsewhere/Note.md"), None);
    }

    #[test]
    fn proposal_access_failure_never_writes_note_even_after_toctou() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-toctou-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let store = Store::new(dir.join("ai"));
        let author = Author { client: "test", session: Some("s1") };
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();

        // 1) Note proposal: check_proposal_access fails, then access.json becomes valid -> Failed, no file created.
        let prop = review::propose_note(&store, author, "Notes/NewNote.md", "new", "# Hello\n").unwrap();
        let pid = prop["id"].as_str().unwrap().to_owned();
        let dest = lib.join("NewNote.md");
        assert!(!dest.exists());

        store.write_access(&serde_json::json!({"libraries": []})).unwrap();
        let err = review::check_proposal_access(&store, &pid).unwrap_err();
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        fail_proposal_access(&store, &pid, &err.to_string());
        let after = store.get_proposal(&pid).unwrap().unwrap();
        assert_eq!(after["status"], "failed");
        assert!(after["error"].as_str().is_some_and(|e| !e.is_empty()));
        assert!(!dest.exists());

        // 2) Edit proposal with marks: check_proposal_access fails, then access.json becomes valid -> Failed, disk & marks untouched.
        let existing = lib.join("Existing.md");
        std::fs::write(&existing, "# Title\n\nOriginal line.\n").unwrap();
        let edit_prop = store
            .create_proposal(
                serde_json::json!({
                    "kind": "edit",
                    "file": existing,
                    "note": "Notes/Existing.md",
                    "edits": [{"old_text": "Original line.", "new_text": "Edited line."}],
                    "marks": ["m1"]
                }),
                marklore_ai::store::now(),
            )
            .unwrap();
        let eid = edit_prop["id"].as_str().unwrap().to_owned();
        store
            .change_marks(&existing, |m| {
                m.push(serde_json::json!({"id": "m1", "proposal": eid, "quote": "Original", "text": "fix"}));
                Ok(())
            })
            .unwrap();

        store.write_access(&serde_json::json!({"libraries": []})).unwrap();
        let edit_err = review::check_proposal_access(&store, &eid).unwrap_err();
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        fail_proposal_access(&store, &eid, &edit_err.to_string());
        let after_edit = store.get_proposal(&eid).unwrap().unwrap();
        assert_eq!(after_edit["status"], "failed");
        assert!(after_edit["error"].as_str().is_some_and(|e| !e.is_empty()));
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "# Title\n\nOriginal line.\n");
        assert_eq!(store.marks_of(&existing).unwrap()["marks"].as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_highlight_uses_translated_prefix_byte_length() {
        for (zh, en) in [("你：", "You: "), ("AI：", "AI: ")] {
            assert_eq!(marklore_core::i18n::lookup_en(zh), Some(en));
            for prefix in [zh, en] {
                let (content, range) = super::turn_text_and_highlight(prefix, "hello");
                assert!(content.is_char_boundary(range.end));
                assert_eq!(&content[range.clone()], prefix);
                assert_eq!(&content[range.end..], "hello");
            }
        }
    }

    /// An accepted edit waits for its queue turn, then goes in only if the
    /// tab is still open on the proposal's note (after any queued move) with
    /// the reviewed text; a closed, retargeted or saved-as tab refuses.
    #[test]
    fn queued_accepted_edit_checks_the_editor_again() {
        let dir = std::env::temp_dir().join("marklore-aimarks-fits");
        let note = dir.join("Note.md");
        let other = dir.join("Saved as.md");
        let fits = super::accepted_edit_fits;
        assert!(fits(true, &note, &note, "text", "text"));
        assert!(!fits(false, &note, &note, "text", "text"));
        assert!(!fits(true, &other, &note, "text", "text"));
        assert!(!fits(true, &note, &note, "typed", "text"));
    }

    #[test]
    fn characterize_ai_marks_panel_and_card_placement() {
        use super::{Anchor, Bounds, place_ai_mark_card, place_ai_marks_panel, point, px};
        use gpui::size;
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Panel (380 px): right-aligned with +24 px offset, 8 px below trigger, clamped at both edges.
        assert_eq!(place_ai_marks_panel(b(900.0, 8.0, 28.0, 28.0), vp), (point(px(572.0), px(44.0)), px(380.0)));
        assert_eq!(place_ai_marks_panel(b(900.0, 740.0, 28.0, 28.0), vp), (point(px(572.0), px(776.0)), px(380.0)));
        assert_eq!(place_ai_marks_panel(b(40.0, 8.0, 28.0, 28.0), vp), (point(px(8.0), px(44.0)), px(380.0)));
        assert_eq!(place_ai_marks_panel(b(965.0, 8.0, 28.0, 28.0), vp), (point(px(612.0), px(44.0)), px(380.0)));
        assert_eq!(
            place_ai_marks_panel(b(200.0, 8.0, 28.0, 28.0), size(px(300.0), px(800.0))),
            (point(px(8.0), px(44.0)), px(284.0))
        );

        // Card (340 px) inside docked editor pane (224..776): room below, flip above (BottomLeft),
        // long card flip, left/right pane-edge clamping, and unanchored fallback.
        let pane = b(224.0, 40.0, 552.0, 760.0);
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 200.0, 80.0, 20.0)), px(160.0), pane, vp),
            (point(px(300.0), px(228.0)), Anchor::TopLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 700.0, 80.0, 20.0)), px(160.0), pane, vp),
            (point(px(300.0), px(692.0)), Anchor::BottomLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 450.0, 80.0, 20.0)), px(380.0), pane, vp),
            (point(px(300.0), px(442.0)), Anchor::BottomLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(226.0, 200.0, 80.0, 20.0)), px(160.0), pane, vp),
            (point(px(232.0), px(228.0)), Anchor::TopLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(600.0, 200.0, 80.0, 20.0)), px(160.0), pane, vp),
            (point(px(428.0), px(228.0)), Anchor::TopLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(None, px(160.0), pane, vp),
            (point(px(428.0), px(52.0)), Anchor::TopLeft, px(340.0))
        );

        // Tall card where neither Below nor Above fits within 8 px margin stays Above (BottomLeft),
        // keeping frame-1 (160 px estimate) and frame-2 (510 px measured) on the same side.
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 405.0, 80.0, 24.0)), px(400.0), pane, vp),
            (point(px(300.0), px(397.0)), Anchor::BottomLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 510.0, 80.0, 120.0)), px(160.0), pane, vp),
            (point(px(300.0), px(502.0)), Anchor::BottomLeft, px(340.0))
        );
        assert_eq!(
            place_ai_mark_card(Some(b(300.0, 510.0, 80.0, 120.0)), px(510.0), pane, vp),
            (point(px(300.0), px(502.0)), Anchor::BottomLeft, px(340.0))
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_ai_marks_window_geometry_keys_and_focus() {
        use super::{
            Bounds, CARD_W, CardFocus, MouseButton, PanelFocus, Shell, marks,
            place_ai_marks_panel, point, px, space, store_file,
        };
        use gpui::{Modifiers, size};

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-popups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Note.md");
        let text = "# Title\n\nFirst marked sentence.\n\nSecond marked sentence.\n\nThird replied sentence.\n";
        std::fs::write(&note, text).unwrap();

        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        let plain_note = store_file(&note);
        store
            .change_marks(&plain_note, |list| {
                list.push(serde_json::json!({
                    "id": "m1",
                    "quote": "First marked sentence.",
                    "text": "Explain first"
                }));
                list.push(serde_json::json!({
                    "id": "m2",
                    "quote": "Second marked sentence.",
                    "text": "Explain second"
                }));
                list.push(serde_json::json!({
                    "id": "m3",
                    "quote": "Third replied sentence.",
                    "text": "Check third",
                    "answer": {"text": "Looks good."}
                }));
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();
        assert_eq!(snap.marks.len(), 3);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::bind_keys(cx);
        });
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
            page_scale: 1.0,
        };
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let store_cl = store.clone();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_note_link(note.clone(), None, w, cx);
                s.ai_marks.watcher = None;
                s.ai_marks.store = store_cl;
                s.take_ai_marks(snap, w, cx);
            });
        });
        vcx.run_until_parked();

        // 1) AI marks panel: toolbar anchor, 8 px gap, focus on ai_marks.focus, Up/Down/Page/Home/End/Tab/Escape/click-away.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_marks_panel(w, cx)));
        vcx.run_until_parked();
        let (btn_b, panel_b) = vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.ai_marks.panel);
            assert!(s.ai_marks.focus.is_focused(w));
            assert_eq!(s.ai_marks.panel_focus, Some(PanelFocus::Mark("m1".into())));
            (s.ai_marks.button_bounds.get().unwrap(), s.ai_marks.bounds.get().expect("panel painted"))
        });
        let round_px = |v: super::Pixels| px(f32::from(v).round());
        let (exp_panel_pos, exp_panel_w) = place_ai_marks_panel(btn_b, size(px(1000.0), px(800.0)));
        assert_eq!(panel_b.origin, point(round_px(exp_panel_pos.x), round_px(exp_panel_pos.y)));
        assert_eq!(panel_b.size.width, exp_panel_w);

        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m3".into())));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m1".into())));
        vcx.simulate_keystrokes("pagedown");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m3".into())));
        vcx.simulate_keystrokes("pageup");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m1".into())));
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m3".into())));
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m1".into())));
        vcx.simulate_keystrokes("tab");
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()),
            Some(PanelFocus::RemoveMark("m1".into()))
        );
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.panel_focus.clone()), Some(PanelFocus::Mark("m1".into())));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).ai_marks.panel));

        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_marks_panel(w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_down(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).ai_marks.panel));

        // 2) Annotation card with input (Open mark): input holds focus, room-below placement, Escape closes.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_mark("m1", w, cx)));
        vcx.run_until_parked();
        let card_b = vcx.update(|w, cx| {
            let s = shell.read(cx);
            let c = s.ai_marks.card.as_ref().expect("card open");
            assert!(c.input.as_ref().unwrap().read(cx).focus.is_focused(w));
            s.ai_marks.bounds.get().expect("card painted")
        });
        assert_eq!(card_b.size.width, px(CARD_W));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.card.is_none()));

        // Near bottom of window (fallback anchor at y = 720): flips above on first frame (bottom == 712).
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.passages.remove("m1");
                s.open_ai_mark("m1", w, cx);
                if let Some(c) = &mut s.ai_marks.card {
                    c.fallback = Some(Bounds::new(point(px(260.0), px(720.0)), size(px(80.0), px(20.0))));
                }
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let flipped_b = vcx.update(|_, cx| shell.read(cx).ai_marks.bounds.get().unwrap());
        assert_eq!(round_px(flipped_b.bottom()), px(720.0 - space::S2));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();

        // 3) Annotation card without input (Replied mark m3): ai_marks.focus in AiMarksCard, Tab/Shift-Tab/Enter/click-away.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_mark("m3", w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.ai_marks.focus.is_focused(w));
            assert_eq!(s.ai_marks.card_focus, Some(CardFocus::FollowUp));
        });
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.card_focus), Some(CardFocus::Remove));
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.card_focus), Some(CardFocus::Close));
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.card_focus), Some(CardFocus::FollowUp));
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.card_focus), Some(CardFocus::Close));
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.card_focus), Some(CardFocus::FollowUp));

        // Enter on FollowUp opens follow-up input and focuses it; outside click dismisses card.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            let inp = s.ai_marks.card.as_ref().unwrap().input.as_ref().expect("follow-up input");
            assert!(inp.read(cx).focus.is_focused(w));
        });
        vcx.simulate_mouse_down(point(px(40.0), px(700.0)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(point(px(40.0), px(700.0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.card.is_none()));

        // 4) A mark whose passage is gone from the note says so in its panel row and its card.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_marks_panel(w, cx)));
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.lost.is_empty()));
        assert!(vcx.debug_bounds("ai-mark-row-lost").is_none());
        store
            .change_marks(&plain_note, |list| {
                list[1]["quote"] = serde_json::json!("Sentence no longer here.");
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.take_ai_marks(snap, w, cx)));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).ai_marks.lost.iter().cloned().collect::<Vec<_>>()),
            ["m2"]
        );
        assert!(vcx.debug_bounds("ai-mark-row-lost").is_some());
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_mark("m1", w, cx)));
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("ai-mark-card-lost").is_none());
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_mark("m2", w, cx)));
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("ai-mark-card-lost").is_some());
        // The Source view places no marks, so it calls none of them lost.
        vcx.update(|w, cx| {
            let editor = shell.read(cx).editor().cloned().unwrap();
            editor.update(cx, |ed, cx| ed.set_mode(crate::modes::Mode::Source, w, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.lost.is_empty()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A display formula selected as a block, alone or at an end of a longer
    /// selection, is marked with all its text.
    #[cfg(feature = "shot")]
    #[test]
    fn a_display_formula_selected_as_a_block_is_marked_whole() {
        use marklore_core::edit::{Caret, TextPath};

        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            let text = "Take it\n\n\\[x + y\\]\n\nLast\n".to_owned();
            crate::editor::Editor::from_text("a.md".into(), text, None, style, "test", 18, std::path::PathBuf::new(), cx)
        });
        vcx.run_until_parked();
        let marked = |e: &crate::editor::Editor| {
            let (a, b) = e.ai_mark_selection()?;
            let mut map = super::Positions::new(&e.doc);
            map.selected(&e.doc, &a, &b).map(|r| map.text[r].to_owned())
        };
        vcx.update(|_, cx| ed.update(cx, |e, _| {
            let formula = Caret { path: TextPath::top(1), at: 0 };
            e.anchor = Some(formula.clone());
            e.caret = formula;
            assert_eq!(marked(e), None);
            e.sel_edge_mut().anchor_before = true;
            e.sel_edge_mut().head_after = true;
            assert_eq!(marked(e).as_deref(), Some("x + y"));
            e.anchor = Some(Caret { path: TextPath::top(0), at: 5 });
            e.sel_edge_mut().anchor_before = false;
            assert_eq!(marked(e).as_deref(), Some("it\n\n\\[x + y"));
        }));
    }

    /// The assistant reads the marked notes from their files, so a marked note
    /// with unsaved changes holds it back; other notes do not.
    #[cfg(feature = "shot")]
    #[test]
    fn a_marked_note_with_unsaved_changes_holds_the_assistant_back() {
        use super::{ASK, PanelFocus, Shell, marks, store_file};
        use marklore_core::edit::{Caret, TextPath};
        use marklore_core::i18n::t;

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let (marked, answered, plain) = (lib.join("a.md"), lib.join("b.md"), lib.join("c.md"));
        for note in [&marked, &answered, &plain] {
            std::fs::write(note, "Some text.\n").unwrap();
        }
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&store_file(&marked), |list| {
                list.push(serde_json::json!({"id": "m1", "quote": "Some text.", "text": "Explain"}));
                Ok(())
            })
            .unwrap();
        store
            .change_marks(&store_file(&answered), |list| {
                list.push(serde_json::json!({
                    "id": "m2", "quote": "Some text.", "text": "Check", "answer": {"text": "Looks good."}
                }));
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();
        assert_eq!(snap.marks.len(), 2);

        crate::editor::enable_test_clipboard();
        let mut cx = gpui::TestAppContext::single();
        let style = crate::editor::state_tests::test_style();
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            s.ai_marks.watcher = None;
            s.ai_marks.store = store.clone();
            s.take_ai_marks(snap, w, cx);
        }));
        for (note, held) in [(&plain, false), (&answered, false), (&marked, true)] {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_note_link(note.clone(), None, w, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                let editor = shell.read(cx).editor().cloned().expect("the note is open");
                assert!(!shell.read(cx).marked_note_unsaved(cx));
                editor.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.caret = Caret { path: TextPath::top(0), at: 0 };
                    gpui::EntityInputHandler::replace_text_in_range(e, None, "New. ", w, cx);
                    assert!(e.has_changes());
                });
                assert_eq!(shell.read(cx).marked_note_unsaved(cx), held, "{}", note.display());
            });
        }
        vcx.update(|w, cx| shell.update(cx, |s, cx| {
            s.start_ai_run(w, cx);
            assert!(!s.ai_marks.run_busy);
            assert_eq!(&*s.toast.as_ref().unwrap().message, t("有标记的笔记还没有保存，请先保存"));
            s.ai_marks.panel_focus = Some(PanelFocus::CopyAsk);
            s.activate_ai_panel_focus(w, cx);
            assert_eq!(crate::editor::read_test_clipboard_text().as_deref(), Some(t(ASK)));
            assert_eq!(&*s.toast.as_ref().unwrap().message, t("已复制；有标记的笔记还没有保存，请先保存"));
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fold in raw HTML hides texts, and never moves a hit, a mark or a
    /// selection to another one.
    #[cfg(feature = "shot")]
    #[test]
    fn a_click_on_a_fold_in_raw_html_keeps_hits_marks_and_selection_on_their_texts() {
        use super::{MouseButton, Shell, marks, point, px, store_file};
        use crate::editor::Editor;
        use crate::find_replace::HitSpan;
        use gpui::{Modifiers, VisualTestContext, size};
        use marklore_core::Document;
        use marklore_core::edit::TextPath;

        const NOTE: &str = "Intro needle.\n\nMore.\n\nMore.\n\nMore.\n\n<div>\n<details><summary>First</summary><p>hidden needle one</p></details>\n<p>middle needle</p>\n<details open><summary>Second</summary><p>shown needle two</p></details>\n<p>last needle</p>\n<p>tail needle</p>\n</div>\n";
        const MARKED: [&str; 3] = ["hidden needle one", "shown needle two", "tail needle"];
        let raw = TextPath::top(4);

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-folds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("a.md");
        std::fs::write(&note, NOTE).unwrap();
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&store_file(&note), |list| {
                for quote in MARKED {
                    list.push(serde_json::json!({"id": quote, "quote": quote, "text": "Explain"}));
                }
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();
        assert_eq!(snap.marks.len(), MARKED.len());

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::editor::state_tests::test_style();
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.take_ai_marks(snap, w, cx);
                s.open_note_link(note.clone(), None, w, cx);
            })
        });
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the note is open"));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.open_find(w, cx);
                e.find_input.update(cx, |input, cx| input.set_text("needle", cx));
                e.refresh_find(true, cx);
            });
        });
        vcx.run_until_parked();
        // The first frame shows where the hit is, and the next one brings it out from under the bar.
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Each text of the block has its own hit and mark, and those of `shown` are painted.
        let check = |e: &Editor, when: &str, shown: &[&str]| {
            let texts = e.doc.raw_html_slots(&raw).expect("the raw block");
            let (mut painted, mut marked) = (Vec::new(), Vec::new());
            for (number, slot) in texts.slots.iter().enumerate() {
                let (path, text) = (Document::raw_html_path(&raw, number), slot.flat.text.as_str());
                let hits = e.find_text_hits(&path);
                let found: Vec<&str> = hits
                    .iter()
                    .flat_map(|(spans, _)| spans)
                    .map(|span| match span {
                        HitSpan::Flat(range) => &text[range.clone()],
                        HitSpan::Atom { .. } => "an object",
                    })
                    .collect();
                assert_eq!(found, text.matches("needle").collect::<Vec<_>>(), "{when}: the hits on {text:?}");
                for span in e.ai_marks.spans.get(&path).into_iter().flatten() {
                    assert_eq!(&text[span.range.clone()], span.id, "{when}: the mark on {text:?}");
                    marked.push(span.id.clone());
                }
                if let Some((_, layout)) = e.painted.get(&path) {
                    assert_eq!(layout.flat.text, text, "{when}");
                    painted.push(text);
                }
            }
            assert_eq!(marked, MARKED, "{when}");
            assert_eq!(painted, shown, "{when}");
        };
        let click_fold = |vcx: &mut VisualTestContext, summary: &str| {
            let at = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let hits = e.fold_hits.borrow();
                let marker = hits.iter().find(|(path, _)| e.doc.flat(path).is_some_and(|flat| flat.text == summary));
                marker.expect("the marker is painted").1.center()
            });
            vcx.simulate_click(at, Modifiers::default());
            vcx.run_until_parked();
        };

        let as_read = ["First", "middle needle", "Second", "shown needle two", "last needle", "tail needle"];
        vcx.update(|_, cx| check(ed.read(cx), "as the source has it", &as_read));
        click_fold(&mut *vcx, "First");
        let opened = ["First", "hidden needle one", "middle needle", "Second", "shown needle two", "last needle", "tail needle"];
        vcx.update(|_, cx| check(ed.read(cx), "the first opened", &opened));
        click_fold(&mut *vcx, "Second");
        let closed = ["First", "hidden needle one", "middle needle", "Second", "last needle", "tail needle"];
        vcx.update(|_, cx| check(ed.read(cx), "the second closed", &closed));

        // Dragged over a text behind the opened fold, and over one behind the closed one.
        for wanted in ["middle needle", "last needle"] {
            let bounds = vcx.update(|_, cx| {
                let painted = &ed.read(cx).painted;
                painted.values().find(|(_, layout)| layout.flat.text == wanted).expect("the text is painted").0
            });
            let (from, to) = (point(bounds.left() + px(1.0), bounds.center().y), point(bounds.right() - px(1.0), bounds.center().y));
            vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let (a, b) = e.sel().expect("a selection");
                assert_eq!(a.path, b.path);
                assert_eq!(&e.doc.flat(&a.path).unwrap().text[a.at..b.at], wanted);
            });
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.anchor = None;
                    cx.notify();
                })
            });
            vcx.run_until_parked();
        }

        // A step to the hit in the closed fold opens it.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                for _ in 0..e.find.as_ref().unwrap().matches.len() {
                    e.step_find(true, w, cx);
                }
                assert!(e.doc.html_details_is_open(&raw, 1, true));
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| check(ed.read(cx), "after the steps", &opened));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The parts of a mark stand in reading order within a block too, raw HTML among them, so
    /// going to the mark goes to where it begins.
    #[cfg(feature = "shot")]
    #[test]
    fn a_mark_over_raw_html_in_a_list_begins_at_its_first_text() {
        use super::{Shell, marks, store_file};
        use marklore_core::Document;
        use marklore_core::edit::{Step, TextPath};

        const NOTE: &str = "- one\n\n  <p>two</p>\n\n  three\n\nEnd.\n";
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("a.md");
        std::fs::write(&note, NOTE).unwrap();
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&store_file(&note), |list| {
                list.push(serde_json::json!({"id": "m1", "quote": "two</p>\n\n  three", "text": "Explain"}));
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let style = crate::editor::state_tests::test_style();
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.take_ai_marks(snap, w, cx);
                s.open_note_link(note.clone(), None, w, cx);
            })
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let in_item = |child| TextPath { steps: vec![Step::List(0, child)], ..TextPath::top(0) };
            let two = Document::raw_html_path(&in_item(1), 0);
            assert_eq!(shell.read(cx).ai_marks.passages["m1"], [(two, 0..3), (in_item(2), 0..5)]);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A mark far down a raw block is brought into sight by going to it, in a
    /// cell a selection takes and behind a fold where none does, and a click
    /// on its words as drawn opens it.
    #[cfg(feature = "shot")]
    #[test]
    fn going_to_a_mark_in_a_long_raw_block_shows_it_and_a_click_on_it_opens_it() {
        use super::{CardKind, OpenDisposition, Shell, marks, store_file};
        use crate::find_replace::HitSpan;
        use gpui::{Modifiers, VisualTestContext, px, size};
        use marklore_core::Document;
        use marklore_core::edit::TextPath;

        const WORDS: &str = "marked words";
        let rows = |word: &str| (1..=120).map(|i| format!("<tr><td>{word} {i}</td></tr>\n")).collect::<String>();
        let table = format!("<table>\n{}<tr><td>the {WORDS}</td></tr>\n{}</table>\n", rows("Above"), rows("Below"));
        let lines = |word: &str| (1..=60).map(|i| format!("<p>{word} {i}</p>\n")).collect::<String>();
        let fold = format!(
            "{}<details><summary>Fold</summary>\n{}<p>the {WORDS}</p>\n{}</details>\n",
            lines("Shown"), lines("Hidden"), lines("Below"),
        );
        let deep = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let quote: String = fold.lines().map(|line| format!("{deep}{line}\n")).collect();
        for (name, block, selectable) in [("table", table, true), ("quote", quote, false)] {
            let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-far-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let lib = dir.join("Notes");
            std::fs::create_dir_all(&lib).unwrap();
            let note = lib.join("a.md");
            std::fs::write(&note, format!("Intro.\n\n{block}\nEnd.\n")).unwrap();
            let store = Store::new(dir.join("ai"));
            store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
            store
                .change_marks(&store_file(&note), |list| {
                    list.push(serde_json::json!({"id": "m1", "quote": WORDS, "text": "Explain"}));
                    Ok(())
                })
                .unwrap();
            let snap = marks::snapshot(&store).unwrap();

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let style = crate::editor::state_tests::test_style();
            let cfg_path = dir.join("settings.cfg");
            let (shell, vcx) = cx.add_window_view(|window, cx| {
                Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
            });
            vcx.simulate_resize(size(px(1000.0), px(800.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    s.ai_marks.watcher = None;
                    s.ai_marks.store = store.clone();
                    s.take_ai_marks(snap, w, cx);
                    s.open_note_link(note.clone(), None, w, cx);
                })
            });
            vcx.run_until_parked();
            let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the note is open"));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
            vcx.run_until_parked();

            let (path, words) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let raw = if name == "quote" {
                    marklore_core::quote::raw_quote_path(&e.doc, 1)
                } else {
                    TextPath::top(1)
                };
                let texts = e.doc.raw_texts(&raw).expect("a raw block");
                let (number, text) = texts.in_order().find(|(_, text)| text.flat.text.contains(WORDS)).expect("the marked text");
                let path = Document::raw_html_path(&raw, number);
                assert_eq!(e.doc.raw_html_slot(&path).is_some(), selectable, "{name}");
                assert!(e.drawn_text(&path).is_none(), "{name}: the mark is far down");
                let at = text.flat.text.find(WORDS).expect("the marked words");
                (path, HitSpan::Flat(at..at + WORDS.len()))
            });
            let opened = |vcx: &mut VisualTestContext| {
                vcx.update(|_, cx| {
                    let card = &shell.read(cx).ai_marks.card;
                    card.as_ref().is_some_and(|card| matches!(&card.kind, CardKind::Existing { id, .. } if id == "m1"))
                })
            };
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.reveal_ai_mark("m1", OpenDisposition::Default, w, cx)));
            // Until no frame is asked for any more.
            let rests = (0..40).any(|_| {
                vcx.run_until_parked();
                vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0
            });
            assert!(rests, "{name}: the view keeps moving");
            assert!(opened(&mut *vcx), "{name}: going to a mark opens it");

            vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_ai_marks(false, w, cx)));
            vcx.run_until_parked();
            assert!(!opened(&mut *vcx));
            let at = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let rects = e.drawn_text(&path).expect("the mark is drawn").rects(&words);
                let view = e.list.viewport_bounds();
                assert!(!rects.is_empty() && rects.iter().all(|at| at.is_contained_within(&view)), "{name}: {rects:?} in {view:?}");
                rects[0].center()
            });
            vcx.simulate_click(at, Modifiers::default());
            vcx.run_until_parked();
            assert!(opened(&mut *vcx), "{name}: a click on the marked words opens the mark");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn going_to_a_mark_at_the_end_of_a_long_paragraph_in_a_raw_quote_shows_it() {
        use super::{CardKind, OpenDisposition, Shell, marks, store_file};
        use crate::find_replace::HitSpan;
        use gpui::{Modifiers, px, size};
        use marklore_core::Document;

        const WORDS: &str = "ending marked words";
        let deep = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let mut para = String::new();
        for i in 1..=60 {
            para.push_str(&format!("{deep}Line {i} of a very long paragraph inside a deep quote.\n"));
        }
        para.push_str(&format!("{deep}Here are the {WORDS}.\n"));

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-deep-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("a.md");
        std::fs::write(&note, format!("Intro.\n\n{para}\nEnd.\n")).unwrap();
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&store_file(&note), |list| {
                list.push(serde_json::json!({"id": "m1", "quote": WORDS, "text": "Explain"}));
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::editor::state_tests::test_style();
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.take_ai_marks(snap, w, cx);
                s.open_note_link(note.clone(), None, w, cx);
            })
        });
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the note is open"));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();

        let (path, words) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let raw = marklore_core::quote::raw_quote_path(&e.doc, 1);
            let texts = e.doc.raw_texts(&raw).expect("raw quote texts");
            let (number, text) = texts.in_order().find(|(_, t)| t.flat.text.contains(WORDS)).expect("marked text");
            let path = Document::raw_html_path(&raw, number);
            let at = text.flat.text.find(WORDS).expect("marked words");
            (path, HitSpan::Flat(at..at + WORDS.len()))
        });
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.reveal_ai_mark("m1", OpenDisposition::Default, w, cx)));
        let rests = (0..40).any(|_| {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0
        });
        assert!(rests, "the view keeps moving");
        let at = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let rects = e.drawn_text(&path).expect("the mark is drawn").rects(&words);
            let view = e.list.viewport_bounds();
            assert!(!rects.is_empty() && rects.iter().all(|r| r.is_contained_within(&view)), "{rects:?} in {view:?}");
            rects[0].center()
        });
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_ai_marks(false, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_click(at, Modifiers::default());
        vcx.run_until_parked();
        let opened = vcx.update(|_, cx| {
            let card = &shell.read(cx).ai_marks.card;
            card.as_ref().is_some_and(|card| matches!(&card.kind, CardKind::Existing { id, .. } if id == "m1"))
        });
        assert!(opened, "clicking the end mark opens it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pressing_a_raw_mark_then_scrolling_or_pressing_a_button_does_not_open_it_on_release() {
        use super::{CardKind, MouseButton, Shell, marks, store_file};
        use crate::find_replace::HitSpan;
        use crate::rawdraw::codetoolbar::shot_toolbar;
        use gpui::{Modifiers, px, size};
        use marklore_core::Document;
        use marklore_core::edit::TextPath;

        const WORDS: &str = "gesture marked words";
        let deep = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let spacer: String = (1..=30).map(|i| format!("Spacer {i}.\n\n")).collect();
        let note_body = format!("{deep}<p>the {WORDS}</p>\n\n```rust\nlet btn = 1;\n```\n\n{spacer}");

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-gesture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("a.md");
        std::fs::write(&note, note_body).unwrap();
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&store_file(&note), |list| {
                list.push(serde_json::json!({"id": "m1", "quote": WORDS, "text": "Explain"}));
                Ok(())
            })
            .unwrap();
        let snap = marks::snapshot(&store).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::editor::state_tests::test_style();
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.take_ai_marks(snap, w, cx);
                s.open_note_link(note.clone(), None, w, cx);
            })
        });
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("note open"));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();

        let (mark_pt, wrap_pt) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let raw = marklore_core::quote::raw_quote_path(&e.doc, 0);
            let texts = e.doc.raw_texts(&raw).expect("raw quote texts");
            let (number, text) = texts.in_order().find(|(_, t)| t.flat.text.contains(WORDS)).expect("marked text");
            let path = Document::raw_html_path(&raw, number);
            let at = text.flat.text.find(WORDS).expect("marked words");
            let rects = e.drawn_text(&path).expect("drawn").rects(&HitSpan::Flat(at..at + WORDS.len()));
            let card = shot_toolbar(Some(ed.entity_id()), &TextPath::top(1)).expect("code card");
            (rects[0].center(), card.wrap_bounds.expect("wrap button bounds").center())
        });
        let opened = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                shell.read(cx).ai_marks.card.as_ref().is_some_and(|c| matches!(&c.kind, CardKind::Existing { id, .. } if id == "m1"))
            })
        };

        // 1. Press on mark, scroll away, release -> must not open.
        vcx.simulate_mouse_down(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.update(|w, cx| ed.update(cx, |e, _| { e.list.scroll_by(px(300.0)); w.refresh(); }));
        vcx.run_until_parked();
        vcx.simulate_mouse_up(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!opened(&mut *vcx), "press then scroll then release must not open mark");

        // Scroll back to top.
        vcx.update(|w, cx| ed.update(cx, |e, _| { e.list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) }); w.refresh(); }));
        vcx.run_until_parked();

        // 2. Press on mark, release with Shift, press on button stopping propagation, release on mark -> must not open.
        vcx.simulate_mouse_down(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(mark_pt, MouseButton::Left, Modifiers { shift: true, ..Modifiers::default() });
        vcx.run_until_parked();
        vcx.simulate_mouse_down(wrap_pt, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!opened(&mut *vcx), "stale mark press must not survive button press");

        // 3. Plain click opens the mark.
        vcx.simulate_click(mark_pt, Modifiers::default());
        vcx.run_until_parked();
        assert!(opened(&mut *vcx), "plain click should open mark");

        // 4. Dialog taking over between press and release clears pressed mark.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_ai_marks(false, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_down(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.open_dialog(
                    crate::dialog::ModalDialog {
                        title: "t".into(),
                        message: "m".into(),
                        buttons: Vec::new(),
                        default_ix: 0,
                        cancel_ix: 0,
                    },
                    w,
                    cx,
                );
                e.close_dialog(w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_mouse_up(mark_pt, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!opened(&mut *vcx), "dialog between press and release must end mark press");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn clicking_clipped_code_mark_outside_the_code_card_does_not_open_it() {
        use super::{CardKind, OpenDisposition, Shell, marks, store_file};
        use crate::find_replace::HitSpan;
        use gpui::{Modifiers, px, size};
        use marklore_core::Document;
        use marklore_core::edit::TextPath;

        const WORDS: &str = "hidden_mark_words";
        let deep = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let quote_raw = |body: &str| body.lines().map(|l| format!("{deep}{l}\n")).collect::<String>();
        let long_line = format!("prefix {} {WORDS} {}", "word ".repeat(14), "tail ".repeat(20));
        let long_before: String = (1..=22).map(|i| format!("let val_{i:02} = {i};\n")).collect();
        let long_after: String = (23..=40).map(|i| format!("let val_{i:02} = {i};\n")).collect();
        let cases = [
            ("unwrapped-quote", quote_raw(&format!("```\n{long_line}\n```")), false, false),
            ("folded-quote", quote_raw(&format!("```\n{long_before}let {WORDS} = 0;\n{long_after}```")), true, false),
            ("unwrapped-html", format!("<div>\n<pre><code>{long_line}</code></pre>\n</div>\n"), false, true),
        ];
        for (name, block, folded, selectable) in cases {
            let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-clip-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let lib = dir.join("Notes");
            std::fs::create_dir_all(&lib).unwrap();
            let note = lib.join("a.md");
            std::fs::write(&note, format!("Intro.\n\n{block}\nAfter.\n")).unwrap();
            let store = Store::new(dir.join("ai"));
            store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
            store
                .change_marks(&store_file(&note), |list| {
                    list.push(serde_json::json!({"id": "m1", "quote": WORDS, "text": "Explain"}));
                    Ok(())
                })
                .unwrap();
            let snap = marks::snapshot(&store).unwrap();

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let style = crate::editor::state_tests::test_style();
            let cfg_path = dir.join("settings.cfg");
            let (shell, vcx) = cx.add_window_view(|window, cx| {
                Shell::new(None, Default::default(), style, "test", 18, cfg_path, window, cx)
            });
            // High enough for every line of the folded code to stand inside the view.
            vcx.simulate_resize(size(px(1280.0), px(1200.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    s.ai_marks.watcher = None;
                    s.ai_marks.store = store.clone();
                    s.take_ai_marks(snap, w, cx);
                    s.open_note_link(note.clone(), None, w, cx);
                })
            });
            vcx.run_until_parked();
            let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("note open"));
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
            vcx.run_until_parked();

            let (path, span) = vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    let raw = if matches!(e.doc.node(&TextPath::top(1)), Some(marklore_core::Block::Quote(_))) {
                        marklore_core::quote::raw_quote_path(&e.doc, 1)
                    } else {
                        TextPath::top(1)
                    };
                    let texts = e.doc.raw_texts(&raw).expect("raw texts");
                    let (number, text) = texts.in_order().find(|(_, t)| t.flat.text.contains(WORDS)).expect("mark text");
                    let path = Document::raw_html_path(&raw, number);
                    assert_eq!(e.raw_html_slot_cached(&path).is_some(), selectable, "{name}");
                    if !folded {
                        e.set_code_wrapped(&path, false);
                        cx.notify();
                    }
                    let at = text.flat.text.find(WORDS).expect("words offset");
                    (path, HitSpan::Flat(at..at + WORDS.len()))
                })
            });
            vcx.run_until_parked();
            if !folded {
                // Bring the words between the card's right edge and the view's.
                vcx.update(|_, cx| {
                    ed.update(cx, |e, cx| {
                        let right = e.code_clip(&path).expect("code clip").bounds().right();
                        let between = right + (e.list.viewport_bounds().right() - right) * 0.5;
                        let words = e.drawn_text(&path).expect("code drawn").rects(&span)[0].center();
                        e.table_hits.scroll_box_sideways(&path, words.x - between);
                        cx.notify();
                    })
                });
                vcx.run_until_parked();
            }
            let hidden_pt = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let view = e.list.viewport_bounds();
                let clip = e.code_clip(&path).expect("code clip recorded for every code card").bounds();
                let rects = e.drawn_text(&path).expect("code drawn").rects(&span);
                let pt = rects[0].center();
                assert!(view.contains(&pt), "{name}: expected clipped mark {pt:?} inside viewport {view:?}");
                assert!(!clip.contains(&pt), "{name}: expected mark {pt:?} outside clip {clip:?}");
                assert!(e.code_hides(&path, pt), "{name}: expected code_hides to be true at {pt:?}");
                pt
            });
            let opened = |vcx: &mut gpui::VisualTestContext| {
                vcx.update(|_, cx| {
                    shell.read(cx).ai_marks.card.as_ref().is_some_and(|c| matches!(&c.kind, CardKind::Existing { id, .. } if id == "m1"))
                })
            };
            vcx.simulate_click(hidden_pt, Modifiers::default());
            vcx.run_until_parked();
            assert!(!opened(&mut *vcx), "{name}: click on clipped mark outside card must not open it");

            // Reveal the mark, close the card, and verify clicking the visible mark opens it.
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.reveal_ai_mark("m1", OpenDisposition::Default, w, cx)));
            for _ in 0..40 {
                vcx.run_until_parked();
                if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                    break;
                }
            }
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_ai_marks(false, w, cx)));
            vcx.run_until_parked();
            let shown_pt = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let rects = e.drawn_text(&path).expect("code drawn").rects(&span);
                let pt = rects[0].center();
                assert!(!e.code_hides(&path, pt), "{name}: mark should now be visible at {pt:?}");
                pt
            });
            vcx.simulate_click(shown_pt, Modifiers::default());
            vcx.run_until_parked();
            assert!(opened(&mut *vcx), "{name}: clicking visible mark should open it");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The panel's heading of a note previews it; a mark, and the heading of a
    /// note that is gone, do not, nor does a page behind the panel.
    #[cfg(feature = "shot")]
    #[test]
    fn panel_note_headings_preview_and_the_page_behind_does_not() {
        use super::{Bounds, HashSet, MouseButton, Pixels, Shell, bind_keys, point, px, store_file};
        use crate::indexview::IndexSlot;
        use crate::linkpreview::ContentsSurface;
        use crate::shell_style::motion;
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, VisualTestContext, size};
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-peek-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let lib = dir.0.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let index = lib.join("_目录.md");
        std::fs::write(&index, "# Notes\n\n- [A](a.md)\n- [B](b.md)\n").unwrap();
        std::fs::write(lib.join("a.md"), "# Alpha\n\nAlpha text.\n").unwrap();
        std::fs::write(lib.join("b.md"), "# Beta\n\nBeta text.\n").unwrap();
        let marked = store_file(&lib.join("b.md"));
        let gone = store_file(&lib.join("gone.md"));

        let store = Store::new(dir.0.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        for (file, id) in [(&marked, "m1"), (&gone, "m2")] {
            store
                .change_marks(file, |list| {
                    list.push(serde_json::json!({"id": id, "quote": "Beta text.", "text": "Explain this"}));
                    Ok(())
                })
                .unwrap();
        }
        // Append overflow marks to whichever note group sorts second in `Store::all_marks`
        // so both headings remain inside `panel_b` at scroll offset 0 while the panel overflows.
        let overflow = store
            .all_marks()
            .unwrap()
            .last()
            .and_then(|v| v["file"].as_str())
            .map(PathBuf::from)
            .expect("second mark group");
        store
            .change_marks(&overflow, |list| {
                for i in 0..20 {
                    list.push(serde_json::json!({"id": format!("extra-{i}"), "quote": "Overflow text.", "text": "More context to overflow panel"}));
                }
                Ok(())
            })
            .unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(index), Default::default(), style, "test-aimarks-peek", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.ai_marks.proposals.update(cx, |p, cx| p.set_store(store.clone(), cx));
                s.refresh_ai_marks(w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let ctrl = Modifiers { control: true, ..Default::default() };
        let beside = point(px(2.0), px(2.0));
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let hover = |vcx: &mut VisualTestContext, at| {
            vcx.simulate_mouse_move(beside, None, Modifiers::default());
            vcx.simulate_mouse_move(at, None, ctrl);
            rest(vcx, motion::LINK_PREVIEW_CTRL);
        };
        let shown = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let pk = shell.read(cx).note_peek().read(cx);
                pk.is_visible().then(|| pk.contents_surface())
            })
        };
        let has_panel = |vcx: &mut VisualTestContext| vcx.update(|_, cx| shell.read(cx).ai_marks.panel);
        let open_panel = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_ai_marks_panel(w, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let overlaps = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
        };

        // With nothing over it, a row of the index page opens its note.
        let on_page = vcx.update(|_, cx| {
            let ed = shell.read(cx).editor().expect("the index page is open").read(cx);
            let ix = ed.index_view.as_ref().unwrap();
            let id = ix
                .slots
                .iter()
                .find_map(|slot| match slot {
                    IndexSlot::Entry(row) if row.href == "a.md" => Some(row.ix_id.clone()),
                    _ => None,
                })
                .expect("a row for the note");
            let row = ix.shot_bounds.borrow().rows[&id];
            point(row.left() + row.size.width * 0.25, row.center().y)
        });
        hover(vcx, on_page);
        assert_eq!(shown(vcx), Some(Some(ContentsSurface::Page)));
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("escape");
        assert_eq!(shown(vcx), None);

        // The panel is open: the same row opens nothing.
        open_panel(vcx);
        let panel_b = vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(s.ai_marks.missing, HashSet::from([gone.clone()]));
            assert!(s.is_peek_blocked(cx));
            assert!(!s.allows_contents_peek(ContentsSurface::Page, on_page, cx));
            assert!(!s.allows_contents_peek(ContentsSurface::BreadcrumbMenu, on_page, cx));
            s.ai_marks.bounds.get().expect("the panel was painted")
        });
        assert!(!panel_b.contains(&on_page));
        hover(vcx, on_page);
        assert_eq!(shown(vcx), None);

        // Nor does a mark, or the heading of a note that is gone.
        let heading = vcx.debug_bounds("ai-marks-note:b.md").expect("the heading of the marked note");
        let gone_heading = vcx.debug_bounds("ai-marks-note:gone.md").expect("the heading of the missing note");
        for at in [point(heading.left() + px(20.0), heading.bottom() + px(20.0)), gone_heading.center()] {
            assert!(panel_b.contains(&at), "at={at:?} panel_b={panel_b:?} heading={heading:?} gone={gone_heading:?}");
            hover(vcx, at);
            assert_eq!(shown(vcx), None);
        }

        // The heading opens its note beside the panel, only with Ctrl held.
        vcx.simulate_mouse_move(heading.center(), None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), Some(Some(ContentsSurface::AiMarks)));
        let card_b = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            assert_eq!(pk.active_path(), Some(marked.as_path()));
            pk.card_bounds().expect("the card was painted")
        });
        assert!(!overlaps(card_b, panel_b));

        // Escape closes the card first, then the panel.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (None, true));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!has_panel(vcx));

        // Scrolling over the panel closes the card.
        open_panel(vcx);
        hover(vcx, heading.center());
        assert_eq!(shown(vcx), Some(Some(ContentsSurface::AiMarks)));
        vcx.simulate_event(ScrollEvent {
            position: heading.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: ctrl,
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (Some(Some(ContentsSurface::AiMarks)), true), "Ctrl+touchpad keeps card open");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.simulate_event(ScrollEvent {
            position: heading.center(),
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (Some(Some(ContentsSurface::AiMarks)), true), "upward wheel at top keeps card open");
        vcx.simulate_event(ScrollEvent {
            position: heading.center(),
            delta: ScrollDelta::Lines(point(0.0, -1.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        });
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (None, true));
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.panel_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            });
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // A press on the card leaves the panel open; the card closes with it.
        hover(vcx, heading.center());
        let on_card = vcx
            .update(|_, cx| shell.read(cx).note_peek().read(cx).card_bounds())
            .expect("the card was painted")
            .center();
        vcx.simulate_mouse_move(on_card, None, Modifiers::default());
        vcx.simulate_mouse_down(on_card, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (Some(Some(ContentsSurface::AiMarks)), true));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_ai_marks(true, w, cx)));
        vcx.run_until_parked();
        assert_eq!((shown(vcx), has_panel(vcx)), (None, false));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ai_mark_box_escape_ends_only_drag_and_second_escape_closes_card() {
        use super::{Shell, bind_keys, store_file};
        use gpui::{Modifiers, MouseButton, VisualTestContext, point, px, size};
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            marklore_core::paths::canonical_temp_dir().join(format!("marklore-aimarks-esc-drag-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let lib = dir.0.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("note.md");
        std::fs::write(&note, "# Note\n\nTarget paragraph for mark.\n").unwrap();
        let file = store_file(&note);

        let store = Store::new(dir.0.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        store
            .change_marks(&file, |list| {
                list.push(serde_json::json!({"id": "m1", "quote": "Target paragraph.", "text": "Explain this line with enough words to drag"}));
                Ok(())
            })
            .unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            bind_keys(cx);
        });
        let settings_path = dir.0.join("settings.cfg");
        let style = crate::editor::state_tests::test_style();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            window_no_scroll_layers(w);
            Shell::new(Some(note), Default::default(), style, "test-aimarks-esc-drag", 16, settings_path, w, cx)
        });
        fn window_no_scroll_layers(w: &mut gpui::Window) {
            w.set_scroll_layers(false);
        }
        let vcx: &mut VisualTestContext = vcx;
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, _| w.activate_window());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.ai_marks.proposals.update(cx, |p, cx| p.set_store(store.clone(), cx));
                s.refresh_ai_marks(w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_ai_mark("m1", w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        let (input, input_bounds) = vcx.update(|w, cx| {
            let s = shell.read(cx);
            let c = s.ai_marks.card.as_ref().expect("card open");
            let input = c.input.clone().expect("mark input");
            assert!(input.read(cx).focus.is_focused(w), "mark input focused");
            let b = input.read(cx).scroll_handle().bounds();
            (input, b)
        });
        assert!(input_bounds.size.width > px(40.0) && input_bounds.size.height > px(10.0), "input bounds painted: {input_bounds:?}");
        let from = point(input_bounds.left() + px(12.0), input_bounds.top() + px(12.0));
        let to = point(input_bounds.right() - px(12.0), input_bounds.top() + px(12.0));
        let m = Modifiers::default();
        vcx.simulate_mouse_move(from, None, m);
        vcx.simulate_mouse_down(from, MouseButton::Left, m);
        vcx.simulate_mouse_move(to, MouseButton::Left, m);
        vcx.run_until_parked();
        let dragging_before = vcx.update(|_, cx| {
            input.update(cx, |v, _| v.is_dragging_for_test())
        });
        assert!(dragging_before, "mark input drag active before Escape");

        // First Escape ends only the drag; the AI mark card stays open.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        let (card_still_open, drag_stopped) = vcx.update(|_, cx| {
            (
                shell.read(cx).ai_marks.card.is_some(),
                !input.update(cx, |v, _| v.is_dragging_for_test()),
            )
        });
        assert!(card_still_open, "first Escape during drag must keep AI mark card open");
        assert!(drag_stopped, "first Escape during drag must end drag");

        // Second Escape closes the AI mark card as usual.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.card.is_none()), "second Escape closes AI mark card");
    }
}
