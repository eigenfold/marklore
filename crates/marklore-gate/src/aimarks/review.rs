//! The owner of the AI proposals of open notes (Electron `src/proposals.js`
//! `createProposals`): refreshed when the AI store folder changes (the
//! watcher in `aimarks.rs`); the shell and editors read it, only its own
//! methods change it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EntityId, FocusHandle, ListAlignment, ListOffset,
    ListState, MouseButton, Pixels, Point, ScrollHandle, SharedString, Size, Stateful, Task,
    WeakEntity, Window, div, point, px, size,
};
use marklore_ai::edits::{self, EditError, Revision};
use marklore_ai::review::{self, Decision, Feedback, Verdict};
use marklore_ai::store::{Store, now};
use marklore_core::i18n::{Lang, lang, t, tf};

use super::keys::{
    self, BarBtnTone, ReviewFocus, ReviewScrollDir, action_shell, bar_btn, bar_btn_styled,
    bar_icon_btn, click_shell, key_shell, more_btn, seg_btn, with_shot_probe,
};
use super::{
    ProposalsMenuClose, ProposalsMenuConfirm, ProposalsMenuOpenNewTab, ProposalsMenuDown, ProposalsMenuEnd,
    ProposalsMenuHome, ProposalsMenuPageDown, ProposalsMenuPageUp, ProposalsMenuUp,
    RejectMenuClose, RejectMenuConfirm, RejectMenuDown, RejectMenuUp,
};
use super::proposals::{
    self, ChangeState, Proposal, ProposalKind, RenderKind, ReviewState, ScopeKind,
};
use super::review_doc::{
    self, ChangeKind, CompareDoc, ReviseDoc, ReviseRow, ReviewColors, SourceDoc, SourceItem,
};
use crate::editor::{OpenDisposition, on_open_click};
use crate::ctxmenu::{ListEdge, ListStep, MenuRow, step_list_cursor};
use crate::editor::Editor;
use crate::floating::{
    Align, FloatSpec, Side, mount_in_window, place_floating, record_bounds, record_scroll_bounds,
};
use crate::history::NavAnchor;
use crate::icons::{self, Icon};
use crate::modes::TextKey;
use crate::scrollbar::{OVERDRAW, Scrollbar};
use crate::sections::{self, Place};
use crate::shell::Shell;
use crate::shell_style::{
    ChromeInsets, elevation, layout, radius, space, tabular_nums, ui_font,
};
use crate::smooth_scroll::SmoothScroller;
use crate::theme::{self, ProposalPalette};
use crate::tooltip::Tooltip;

mod pane;

const MENU_W: f32 = 320.0;
const REJECT_MENU_W: f32 = 200.0;
const MENU_MAX_H: f32 = 420.0;
const FALLBACK_ANCHOR_X: f32 = 640.0;
const FALLBACK_ANCHOR_Y: f32 = 72.0;
const FALLBACK_ANCHOR_W: f32 = 20.0;
const FALLBACK_ANCHOR_H: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RejectScope {
    One,
    All,
}

pub(crate) struct ReasonPopup {
    pub scope: RejectScope,
    pub input: Entity<crate::settings_ui::TemplateInput>,
    pub anchor: Bounds<Pixels>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}
const SUMMARY_MIN_W: f32 = 120.0;
const COUNT_MIN_W: f32 = 64.0;
const PROGRESS_MIN_W: f32 = 76.0;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    theme_dark: bool,
    lang: Lang,
    render: RenderKind,
    scope: ScopeKind,
    state_rev: u64,
    /// How the texts were read: see `marklore_core::read`.
    cjk_emphasis: bool,
}

/// What the rows are laid out with.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct RowLook {
    font_px: f32,
    line_height: f32,
    /// The width of the list element, the width inside its padding, and the note's column in it.
    list_w: f32,
    inner_w: f32,
    col_w: f32,
    settings_rev: u64,
}

impl RowLook {
    pub(crate) fn of(ed: &Editor) -> Self {
        let font_px = f32::from(ed.style.size);
        Self {
            font_px,
            line_height: ed.style.line_height,
            list_w: 0.0,
            inner_w: 0.0,
            col_w: 0.0,
            settings_rev: crate::settings::revision(),
        }
    }

    fn at_width(mut self, list_w: f32) -> Self {
        self.list_w = list_w;
        self.inner_w = (list_w - 2.0 * space::S6).max(0.0);
        self.col_w = crate::settings::with_current(|s| s.column_width_in(self.font_px, self.inner_w))
            .min(self.inner_w);
        self
    }
}

enum CachedBody {
    Revise {
        revise: ReviseDoc,
        places: Vec<Place>,
        last_visible: Option<usize>,
    },
    Compare(CompareDoc),
    Source(SourceDoc),
}

impl CachedBody {
    fn row_count(&self) -> usize {
        match self {
            CachedBody::Revise { revise, .. } => revise.rows.len(),
            CachedBody::Compare(cmp) => cmp.cards.len(),
            CachedBody::Source(src) => src.items.len(),
        }
    }
}

struct CachedView {
    key: CacheKey,
    look: RowLook,
    states: Vec<ChangeState>,
    body: CachedBody,
    row_count: usize,
    change_row: Vec<usize>,
    change_kinds: Vec<ChangeKind>,
}

pub(crate) struct ActiveReview {
    pub tab_id: EntityId,
    pub proposal_id: String,
    pub note_path: PathBuf,
    pub kind: ProposalKind,
    pub render: RenderKind,
    pub scope: ScopeKind,
    pub at: usize,
    pub indexes: Vec<usize>,
    pub before_unix: String,
    pub after_unix: String,
    pub revs: Vec<Revision>,
    pub saved_anchor: Option<NavAnchor>,
    pub focus: FocusHandle,
    pub bar_focus: Option<ReviewFocus>,
    pub list: ListState,
    scrollbar: Rc<Scrollbar>,
    smooth: Rc<SmoothScroller>,
    rail_height: Rc<Cell<f32>>,
    last_diagram_compiles: Cell<Option<u64>>,
    cache: RefCell<Option<CachedView>>,
}

fn revise_places(revise: &ReviseDoc, look: RowLook) -> Vec<Place> {
    let blocks: Vec<_> = revise.doc.blocks.iter().map(|e| &e.block).collect();
    sections::places(&blocks, look.font_px)
}

/// The changes the row `row` shows.
fn changes_of_row(body: &CachedBody, row: usize) -> &[usize] {
    match body {
        CachedBody::Revise { revise, .. } => match &revise.rows[row] {
            ReviseRow::Block { changes, .. } | ReviseRow::ChangedBlock { changes, .. } => changes,
            ReviseRow::DeletedBlock { change_ix, .. } => std::slice::from_ref(change_ix),
        },
        CachedBody::Compare(cmp) => std::slice::from_ref(&cmp.cards[row].change_ix),
        CachedBody::Source(src) => match &src.items[row] {
            SourceItem::Hunk { changes, .. } => changes,
            SourceItem::Context(_) | SourceItem::Gap => &[],
        },
    }
}

impl ActiveReview {
    pub fn items(&self) -> &[usize] {
        if self.kind == ProposalKind::Note {
            &[0]
        } else {
            &self.indexes
        }
    }

    fn sync_cache(&self, state: &ReviewState, look: RowLook) {
        let pp = theme::proposal_palette();
        let key = CacheKey {
            theme_dark: theme::current().is_dark(),
            lang: lang(),
            render: self.render,
            scope: self.scope,
            state_rev: state.revision,
            cjk_emphasis: marklore_core::read::cjk_emphasis(),
        };
        let mut guard = self.cache.borrow_mut();
        if guard.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        // Until prepaint we can still adjust answered rows at their last layout.
        let look = guard.as_ref().map_or(look, |old| old.look);
        let states = state.states_for(&self.proposal_id, self.items());
        let colors = review_colors(pp);
        let is_note = self.kind == ProposalKind::Note;
        let (body, change_row, change_kinds) = match self.render {
            RenderKind::Rendered if is_note || self.scope == ScopeKind::Full => {
                let revise = review_doc::build_revise_doc(
                    &self.before_unix,
                    &self.after_unix,
                    &self.revs,
                    &states,
                    &colors,
                );
                let places = revise_places(&revise, look);
                let last_visible = sections::last_visible_row(revise.doc.blocks.len(), |b| {
                    revise.footnotes.is_def_block(b)
                });
                let change_row = revise.change_row.clone();
                let change_kinds = revise.change_kinds.clone();
                (
                    CachedBody::Revise {
                        revise,
                        places,
                        last_visible,
                    },
                    change_row,
                    change_kinds,
                )
            }
            RenderKind::Rendered => {
                let cmp = review_doc::build_compare_doc(
                    &self.before_unix,
                    &self.after_unix,
                    &self.revs,
                    &states,
                    &colors,
                );
                let change_row = (0..cmp.cards.len()).collect();
                let change_kinds = cmp.cards.iter().map(|c| c.kind).collect();
                (CachedBody::Compare(cmp), change_row, change_kinds)
            }
            RenderKind::Source => {
                let whole = is_note || self.scope == ScopeKind::Full;
                let src = review_doc::build_source_doc(
                    &self.before_unix,
                    &self.after_unix,
                    &self.revs,
                    &states,
                    whole,
                    is_note,
                );
                let change_row = src.change_item.clone();
                let change_kinds = src.change_kinds.clone();
                (CachedBody::Source(src), change_row, change_kinds)
            }
        };
        let row_count = body.row_count();
        let same_rows = guard.as_ref().filter(|old| {
            old.row_count == row_count && old.key.render == key.render && old.key.scope == key.scope
        });
        if let Some(old) = same_rows {
            self.measure_answered(old, &body, &states, look);
        } else {
            self.stop_scrolling();
            self.list.reset(row_count);
        }
        *guard = Some(CachedView {
            key,
            look,
            states,
            body,
            row_count,
            change_row,
            change_kinds,
        });
    }

    fn sync_heights(&self, look: RowLook) {
        let mut guard = self.cache.borrow_mut();
        let Some(cache) = guard.as_mut() else { return };
        let changed = cache.look != look;
        if changed {
            if (cache.look.font_px != look.font_px || cache.look.settings_rev != look.settings_rev)
                && let CachedBody::Revise { revise, places, .. } = &mut cache.body
            {
                *places = revise_places(revise, look);
            }
            cache.look = look;
            self.stop_scrolling();
        }
        let compiles = crate::diagram_view::stats().compiles;
        let refresh = self.last_diagram_compiles.replace(Some(compiles)) != Some(compiles);
        self.list.sync_item_height_hints(px(look.list_w - 2.0 * space::S6), changed || refresh, || {
            pane::estimate_rows(&cache.body, look)
        });
    }

    /// Has the rows measured again whose changes got another answer: the answer is told in the
    /// row. Till then each is as tall as it was, with what the answer adds or takes. The others
    /// keep their heights and the page its place.
    fn measure_answered(&self, old: &CachedView, body: &CachedBody, states: &[ChangeState], look: RowLook) {
        let answered: Vec<usize> = (0..old.row_count)
            .filter(|&row| changes_of_row(body, row).iter().any(|&c| old.states.get(c) != states.get(c)))
            .collect();
        if answered.is_empty() {
            return;
        }
        self.stop_scrolling();
        for row in answered {
            let height = pane::estimate_row(body, look, row);
            let height = self.list.item_span(row).map_or(height, |(_, shown)| {
                shown + height - pane::estimate_row(&old.body, look, row)
            });
            self.list.remeasure_item_as(row, height);
        }
    }

    /// The row the current change leads to.
    fn current_row(&self) -> Option<usize> {
        let cache = self.cache.borrow();
        let cache = cache.as_ref()?;
        cache.change_row.get(self.at).copied().filter(|&row| row < cache.row_count)
    }

    /// Scrolls no further than it takes to show a row that is on screen, with the heights the
    /// rows have once they are laid out: an answer may just have made one taller. A row further
    /// off goes to the top of the pane.
    fn reveal_current(&self) {
        let Some(row) = self.current_row() else {
            return;
        };
        self.stop_scrolling();
        if self.list.laid_out_item_range().contains(&row) {
            self.list.scroll_to_reveal_measured_item(row);
        } else {
            self.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.0) });
        }
    }

    /// Ends the glide and lets go of a held thumb: the rows change, or
    /// something else places the page.
    fn stop_scrolling(&self) {
        self.smooth.cancel();
        self.scrollbar.cancel(&self.list);
    }
}

/// A review left, switched or withdrawn stops its glide: its frames would
/// draw the window again for a page nobody shows.
impl Drop for ActiveReview {
    fn drop(&mut self) {
        self.stop_scrolling();
    }
}

fn review_colors(pp: &ProposalPalette) -> ReviewColors {
    ReviewColors {
        add_bg_hex: pp.add_bg_hex,
        add_ink_hex: pp.add_ink_hex,
        del_bg_hex: pp.del_bg_hex,
        del_ink_hex: pp.del_ink_hex,
        dropped_bg_hex: pp.dropped_bg_hex,
        dropped_ink_hex: pp.dropped_ink_hex,
        del_rejected_bg_hex: pp.del_rejected_bg_hex,
    }
}

fn place_review_popup(trigger: Bounds<Pixels>, max_w: f32, view: Size<Pixels>) -> (Point<Pixels>, Pixels) {
    let width = px(max_w).min(view.width - px(layout::POPUP_CLAMP_MARGIN * 2.0));
    let origin = place_floating(FloatSpec {
        gap: space::S1,
        align: Align::End,
        keep: Some(Side::Below),
        ..FloatSpec::in_window(trigger, size(width, px(0.0)), view, Side::Below)
    })
    .origin;
    (origin, width)
}

fn step_proposals_menu(len: usize, current: usize, delta: isize, jump_edge: Option<bool>) -> Option<usize> {
    let step = jump_edge.map_or(ListStep::By(delta), ListStep::Edge);
    let edge = if delta.abs() == 1 { ListEdge::Wrap } else { ListEdge::Clamp };
    step_list_cursor(Some(current), step, len, |_| true, edge)
}

fn step_reject_menu(current: usize, delta: isize) -> usize {
    step_list_cursor(Some(current), ListStep::By(delta), 2, |_| true, ListEdge::Wrap).unwrap_or(0)
}

/// What the bar says about the note a proposal changes, kept while the note's text stays.
struct BarNote {
    tab_id: EntityId,
    proposal_id: String,
    text: TextKey,
    /// The first edit whose old text the note no longer holds.
    stale: Option<(EditError, usize)>,
    changed: bool,
}

pub(crate) struct Proposals {
    store: Store,
    list: Vec<Proposal>,
    /// The notes of `list` that were not on the disk at the last refresh; a
    /// proposed new note is one of them.
    missing: HashSet<PathBuf>,
    /// The ids already reported, to name newly arrived ones once.
    seen: Option<HashSet<String>>,
    refresh_task: Option<Task<()>>,
    shell: WeakEntity<Shell>,
    state: ReviewState,
    chosen: HashMap<EntityId, String>,
    note_tabs: HashMap<EntityId, String>,
    active: Option<ActiveReview>,
    menu_open: bool,
    button_focus: FocusHandle,
    bar_enter_focus: FocusHandle,
    menu_focus: FocusHandle,
    menu_scroll: ScrollHandle,
    menu_index: usize,
    button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    reject_menu: Option<RejectScope>,
    reject_menu_focus: FocusHandle,
    reject_menu_index: usize,
    reject_one_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    reject_all_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    reject_menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    reason_popup: Option<ReasonPopup>,
    busy: bool,
    bar_note: RefCell<Option<BarNote>>,
}

impl Proposals {
    pub(crate) fn new(store: Store, shell: WeakEntity<Shell>, cx: &mut Context<Self>) -> Self {
        Self {
            store,
            list: Vec::new(),
            missing: HashSet::new(),
            seen: None,
            refresh_task: None,
            shell,
            state: ReviewState::default(),
            chosen: HashMap::new(),
            note_tabs: HashMap::new(),
            active: None,
            menu_open: false,
            button_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            bar_enter_focus: cx.focus_handle().tab_stop(true).tab_index(0),
            menu_focus: cx.focus_handle(),
            menu_scroll: ScrollHandle::new(),
            menu_index: 0,
            button_bounds: Rc::default(),
            menu_bounds: Rc::default(),
            reject_menu: None,
            reject_menu_focus: cx.focus_handle(),
            reject_menu_index: 0,
            reject_one_bounds: Rc::default(),
            reject_all_bounds: Rc::default(),
            reject_menu_bounds: Rc::default(),
            reason_popup: None,
            busy: false,
            bar_note: RefCell::new(None),
        }
    }

    pub(crate) fn list(&self) -> &[Proposal] {
        &self.list
    }

    pub(crate) fn is_menu_open(&self) -> bool {
        self.menu_open
    }

    /// Whether a popup is up. The menu of an empty list is not drawn.
    pub(crate) fn has_popup(&self) -> bool {
        (self.menu_open && !self.list.is_empty()) || self.reject_menu.is_some() || self.reason_popup.is_some()
    }

    pub(crate) fn menu_focus_handle(&self) -> FocusHandle {
        self.menu_focus.clone()
    }

    pub(crate) fn active_bar_focus(&self) -> Option<ReviewFocus> {
        self.active.as_ref().and_then(|a| a.bar_focus)
    }

    pub(crate) fn selected_menu_proposal_id(&self) -> Option<String> {
        self.list.get(self.menu_index).map(|p| p.id.clone())
    }

    pub(crate) fn selected_reject_choice(&self) -> Option<(RejectScope, bool)> {
        self.reject_menu.map(|s| (s, self.reject_menu_index == 1))
    }

    pub(crate) fn move_menu(&mut self, delta: isize, jump_edge: Option<bool>, cx: &mut Context<Self>) {
        let Some(next) = step_proposals_menu(self.list.len(), self.menu_index, delta, jump_edge) else {
            return;
        };
        self.menu_index = next;
        // The heading is the menu's first child; the first row brings it back into view.
        self.menu_scroll.scroll_to_item(if next == 0 { 0 } else { next + 1 });
        cx.notify();
    }

    pub(crate) fn move_reject_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.reject_menu_index = step_reject_menu(self.reject_menu_index, delta);
        cx.notify();
    }

    pub(crate) fn scroll_review(&mut self, dir: ReviewScrollDir, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = &self.active else { return };
        let view_h = active.rail_height.get().max(160.0);
        let page = (view_h * 0.85).max(160.0);
        let line = space::S6 * 2.0;
        match dir {
            ReviewScrollDir::Up => active.smooth.scroll_by(-line, window, cx),
            ReviewScrollDir::Down => active.smooth.scroll_by(line, window, cx),
            ReviewScrollDir::PageUp => active.smooth.scroll_by(-page, window, cx),
            ReviewScrollDir::PageDown => active.smooth.scroll_by(page, window, cx),
            // The ends are jumps, as on the start page: a glide only knows the estimated length.
            ReviewScrollDir::Top => {
                active.stop_scrolling();
                active.list.scroll_to(ListOffset::default());
            }
            ReviewScrollDir::Bottom => {
                active.stop_scrolling();
                active.list.scroll_to_end();
            }
        }
        cx.notify();
    }

    pub(crate) fn tab_review_bar(&mut self, backward: bool, multi: bool, cx: &mut Context<Self>) {
        let Some(active) = &mut self.active else { return };
        let order = keys::review_focus_order(multi, active.kind == ProposalKind::Note, active.items().len(), self.busy);
        active.bar_focus = keys::step_wrap(&order, active.bar_focus.as_ref(), backward);
        cx.notify();
    }

    pub(crate) fn set_bar_focus(&mut self, focus: Option<ReviewFocus>, cx: &mut Context<Self>) {
        if let Some(active) = &mut self.active && active.bar_focus != focus {
            active.bar_focus = focus;
            cx.notify();
        }
    }

    pub(crate) fn clear_bar_focus(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = &mut self.active
            && active.bar_focus.take().is_some()
        {
            cx.notify();
        }
    }

    pub(crate) fn set_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.menu_open != open {
            self.menu_open = open;
            if !open {
                self.menu_bounds.set(None);
            } else {
                self.menu_index = 0;
                self.menu_scroll.scroll_to_item(0);
                self.reject_menu = None;
                self.reject_menu_bounds.set(None);
                self.reason_popup = None;
            }
            cx.notify();
        }
    }

    pub(crate) fn store(&self) -> Store {
        self.store.clone()
    }

    pub(crate) fn proposal(&self, id: &str) -> Option<&Proposal> {
        self.list.iter().find(|p| p.id == id)
    }

    pub(crate) fn busy(&self) -> bool {
        self.busy
    }

    pub(crate) fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    pub(crate) fn plan_finish_for(
        &self,
        raw_text: &str,
        p: &Proposal,
    ) -> Result<proposals::FinishPlan, (EditError, usize)> {
        self.state.plan_finish(raw_text, p)
    }

    pub(crate) fn finish_forget(&mut self, id: &str, cx: &mut Context<Self>) {
        self.busy = false;
        self.state.forget(id);
        self.refresh(cx);
    }

    pub(crate) fn note_tab_for(&self, pid: &str) -> Option<EntityId> {
        self.note_tabs
            .iter()
            .find_map(|(&tid, p)| (p == pid).then_some(tid))
    }

    pub(crate) fn register_note_tab(&mut self, tab_id: EntityId, pid: String, cx: &mut Context<Self>) {
        self.note_tabs.insert(tab_id, pid.clone());
        self.chosen.insert(tab_id, pid);
        self.menu_open = false;
        self.reject_menu = None;
        self.reject_menu_bounds.set(None);
        self.reason_popup = None;
        cx.notify();
    }

    pub(crate) fn unregister_note_tab_by_proposal(&mut self, pid: &str, cx: &mut Context<Self>) -> Option<EntityId> {
        let tid = self.note_tab_for(pid)?;
        self.note_tabs.remove(&tid);
        self.chosen.remove(&tid);
        cx.notify();
        Some(tid)
    }

    pub(crate) fn note_decision(&self, pid: &str) -> Option<Verdict> {
        self.state.decision_for(pid, 0)
    }

    pub(crate) fn note_owner_note(&self, pid: &str) -> Option<&str> {
        self.state.note_for(pid)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn set_store(&mut self, store: Store, cx: &mut Context<Self>) {
        self.store = store;
        self.seen = None;
        self.refresh(cx);
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_info(
        &self,
        tab_id: Option<EntityId>,
        note_path: Option<&Path>,
    ) -> (
        Option<&str>,
        Option<&ActiveReview>,
        Option<Vec<ChangeState>>,
        Option<usize>,
        Option<&'static str>,
        Option<usize>,
        bool,
        Option<&'static str>,
        Option<String>,
        usize,
        f32,
    ) {
        let chosen = tab_id.and_then(|tid| self.chosen_for_tab(tid, note_path).map(|p| p.id.as_str()));
        let active = self.active.as_ref();
        let states = active.map(|a| self.state.states_for(&a.proposal_id, a.items()));
        let rows = active.and_then(|a| a.cache.borrow().as_ref().map(|c| c.row_count));
        let reject_menu = self.reject_menu.map(|s| match s {
            RejectScope::One => "one",
            RejectScope::All => "all",
        });
        let reject_ix = self.reject_menu.map(|_| self.reject_menu_index);
        let reason_scope = self.reason_popup.as_ref().map(|r| match r.scope {
            RejectScope::One => "one",
            RejectScope::All => "all",
        });
        let reason_note = active.and_then(|a| {
            let pid = &a.proposal_id;
            let ix = a.items().get(a.at).copied().unwrap_or(0);
            self.state
                .note_for(pid)
                .or_else(|| self.state.reason_for(pid, ix))
                .map(str::to_owned)
        });
        (
            chosen,
            active,
            states,
            rows,
            reject_menu,
            reject_ix,
            self.reason_popup.is_some(),
            reason_scope,
            reason_note,
            self.menu_index,
            f32::from(self.menu_scroll.offset().y),
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn review_dump(&self) -> serde_json::Value {
        use marklore_core::{Block, RawKind};
        let Some(active) = self.active.as_ref() else {
            return serde_json::json!({ "active": false });
        };
        let guard = active.cache.borrow();
        let Some(cache) = guard.as_ref() else {
            return serde_json::json!({ "active": true, "cached": false });
        };
        let block_kind = |b: &Block| -> &'static str {
            match b {
                Block::Paragraph(ins)
                    if ins.iter().any(|i| {
                        matches!(i, marklore_core::Inline::Raw { source } if marklore_core::images::parse_inline_image(source).is_some())
                    }) && ins.iter().all(|i| match i {
                        marklore_core::Inline::Text { text, .. } => text.trim().is_empty(),
                        marklore_core::Inline::Raw { .. } | marklore_core::Inline::SoftBreak | marklore_core::Inline::HardBreak => true,
                        _ => false,
                    }) => "image",
                Block::Paragraph(_) => "paragraph",
                Block::Heading { .. } => "heading",
                Block::List { .. } => "list",
                Block::MathDisplay { .. } => "math_display",
                Block::Quote(_) => "quote",
                Block::Details { .. } => "details",
                Block::Columns(_) => "columns",
                Block::Raw { kind: RawKind::Code, source, .. }
                    if crate::diagram::may_be_mermaid(source) && crate::diagram::mermaid_source(source).is_some() => "mermaid",
                Block::Raw { kind: RawKind::Code, .. } => "code",
                Block::Raw { kind: RawKind::Table, .. } => "table",
                Block::Raw { kind: RawKind::Quote, .. } => "quote",
                Block::Raw { kind: RawKind::Html, source, .. } if marklore_core::imglayout::is_html_image_line(source) => "image",
                Block::Raw { kind: RawKind::Html, .. } => "html",
                Block::Raw { kind: RawKind::FrontMatter, .. } => "frontmatter",
                Block::Raw { kind: RawKind::Rule, .. } => "rule",
                Block::Raw { kind: RawKind::IndexRun, .. } => "index_run",
                Block::Raw { kind: RawKind::Other, .. } => "other",
            }
        };
        let doc_dump = |doc: &marklore_core::Document| -> (Vec<&'static str>, Vec<String>) {
            let mut kinds = Vec::with_capacity(doc.blocks.len());
            let mut texts = Vec::new();
            for (b, e) in doc.blocks.iter().enumerate() {
                kinds.push(block_kind(&e.block));
                for p in doc.places_in(b) {
                    if let Some(f) = doc.flat(&p) {
                        texts.push(f.text);
                    }
                }
            }
            (kinds, texts)
        };
        let diag_stats = crate::diagram_view::stats();
        let diag_pending = crate::diagram_view::pending_count();
        match &cache.body {
            CachedBody::Revise { revise, .. } => {
                let rows: Vec<serde_json::Value> = revise
                    .rows
                    .iter()
                    // A list is told once, with the row of its first item.
                    .filter(|r| !matches!(r, ReviseRow::Block { item: Some(1..), .. }))
                    .map(|r| match r {
                        ReviseRow::Block { block_ix, .. } => {
                            let mut told: Vec<&String> = Vec::new();
                            let mut changed = false;
                            for row in &revise.rows {
                                if let ReviseRow::Block { block_ix: b, kind, note, .. } = row
                                    && b == block_ix
                                {
                                    changed |= kind.is_some();
                                    told.extend(note);
                                }
                            }
                            let bk = revise.doc.blocks.get(*block_ix).map(|e| block_kind(&e.block));
                            let texts: Vec<String> = revise
                                .doc
                                .places_in(*block_ix)
                                .into_iter()
                                .filter_map(|p| revise.doc.flat(&p).map(|f| f.text))
                                .collect();
                            serde_json::json!({
                                "kind": "block",
                                "changed": changed,
                                "note": told.first(),
                                "block_kinds": bk.into_iter().collect::<Vec<_>>(),
                                "texts": texts,
                            })
                        }
                        ReviseRow::ChangedBlock { before_doc, after_doc, unfolded, note, .. } => {
                            let (bk, bt) = doc_dump(before_doc);
                            let (ak, at) = doc_dump(after_doc);
                            serde_json::json!({
                                "kind": "changed_block",
                                "note": note,
                                "unfold_details": unfolded.is_some(),
                                "before_kinds": bk,
                                "after_kinds": ak,
                                "before_texts": bt,
                                "after_texts": at,
                            })
                        }
                        ReviseRow::DeletedBlock { doc, .. } => {
                            let (dk, dt) = doc_dump(doc);
                            serde_json::json!({
                                "kind": "deleted_block",
                                "block_kinds": dk,
                                "texts": dt,
                            })
                        }
                    })
                    .collect();
                serde_json::json!({
                    "mode": "revise",
                    "rows": rows,
                    "diagram_pending": diag_pending,
                    "diagram_compiles": diag_stats.compiles,
                })
            }
            CachedBody::Compare(cmp) => {
                let cards: Vec<serde_json::Value> = cmp
                    .cards
                    .iter()
                    .map(|c| {
                        let (bk, bt) = doc_dump(&c.before_doc);
                        let (ak, at) = doc_dump(&c.after_doc);
                        serde_json::json!({
                            "change_ix": c.change_ix,
                            "note": c.note,
                            "unfold_details": c.unfolded.is_some(),
                            "before_kinds": bk,
                            "after_kinds": ak,
                            "before_texts": bt,
                            "after_texts": at,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "mode": "compare",
                    "cards": cards,
                    "diagram_pending": diag_pending,
                    "diagram_compiles": diag_stats.compiles,
                })
            }
            CachedBody::Source(src) => serde_json::json!({
                "mode": "source",
                "item_count": src.items.len(),
            }),
        }
    }

    pub(crate) fn close_popups(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.reject_menu.is_some() || self.reason_popup.is_some();
        if had {
            self.reject_menu = None;
            self.reject_menu_bounds.set(None);
            self.reason_popup = None;
            cx.notify();
        }
        had
    }

    pub(crate) fn toggle_reject_menu(&mut self, scope: RejectScope, cx: &mut Context<Self>) -> Option<FocusHandle> {
        let mut focus = None;
        if self.reject_menu == Some(scope) {
            self.reject_menu = None;
            self.reject_menu_bounds.set(None);
        } else {
            self.menu_open = false;
            self.menu_bounds.set(None);
            self.reason_popup = None;
            self.reject_menu = Some(scope);
            self.reject_menu_index = 0;
            self.reject_menu_bounds.set(None);
            focus = Some(self.reject_menu_focus.clone());
        }
        cx.notify();
        focus
    }

    pub(crate) fn open_reason_popup(&mut self, scope: RejectScope, cx: &mut Context<Self>) -> Option<FocusHandle> {
        let active = self.active.as_ref()?;
        let pid = &active.proposal_id;
        let here_ix = active.items().get(active.at).copied().unwrap_or(0);
        let initial = match scope {
            RejectScope::One => self.state.reason_for(pid, here_ix),
            RejectScope::All => self.state.note_for(pid),
        }
        .unwrap_or("")
        .to_owned();
        let anchor = match scope {
            RejectScope::One => self.reject_one_bounds.get(),
            RejectScope::All => self.reject_all_bounds.get(),
        }
        .unwrap_or_else(|| {
            Bounds::new(
                point(px(FALLBACK_ANCHOR_X), px(FALLBACK_ANCHOR_Y)),
                gpui::size(px(FALLBACK_ANCHOR_W), px(FALLBACK_ANCHOR_H)),
            )
        });
        let font = ui_font(cx);
        let shell = self.shell.clone();
        let max_utf16 = match scope {
            RejectScope::One => marklore_ai::review::MAX_REASON_UTF16,
            RejectScope::All => marklore_ai::review::MAX_OWNER_NOTE_UTF16,
        };
        let input = cx.new(|cx| {
            crate::settings_ui::TemplateInput::for_proposal_reason(
                shell,
                initial,
                t("说明原因（选填）"),
                max_utf16,
                font,
                cx,
            )
        });
        let focus = input.read(cx).focus.clone();
        self.menu_open = false;
        self.menu_bounds.set(None);
        self.reject_menu = None;
        self.reject_menu_bounds.set(None);
        self.reason_popup = Some(ReasonPopup {
            scope,
            input,
            anchor,
            bounds: Rc::default(),
        });
        cx.notify();
        Some(focus)
    }

    pub(crate) fn take_reason_submit(&mut self, cx: &mut Context<Self>) -> Option<(RejectScope, String)> {
        let popup = self.reason_popup.take()?;
        let text = popup.input.read(cx).buf.text.clone();
        cx.notify();
        Some((popup.scope, text))
    }

    pub(crate) fn cancel_reason(&mut self, cx: &mut Context<Self>) -> Option<FocusHandle> {
        if self.reason_popup.take().is_some() {
            cx.notify();
        }
        self.active.as_ref().map(|a| a.focus.clone())
    }

    pub(crate) fn is_reviewing(&self, tab_id: EntityId) -> bool {
        self.active.as_ref().is_some_and(|a| a.tab_id == tab_id)
    }

    /// Whether the proposal under review still applies to `note_text`.
    pub(crate) fn review_fits(&self, note_text: &str) -> bool {
        self.active.as_ref().and_then(|a| self.proposal(&a.proposal_id)).is_none_or(|p| {
            p.kind == ProposalKind::Note || proposals::locate_proposal(note_text, p).is_ok()
        })
    }

    /// Whether `focus` belongs to something that closes with the review.
    pub(crate) fn review_holds(&self, focus: &FocusHandle, cx: &App) -> bool {
        self.active.as_ref().is_some_and(|a| a.focus == *focus)
            || self.reject_menu_focus == *focus
            || self.reason_popup.as_ref().is_some_and(|r| r.input.read(cx).focus == *focus)
    }

    pub(crate) fn active_tab_id(&self) -> Option<EntityId> {
        self.active.as_ref().map(|a| a.tab_id)
    }

    pub(crate) fn active_focus(&self) -> Option<FocusHandle> {
        self.active.as_ref().map(|a| a.focus.clone())
    }

    pub(crate) fn for_tab<'a>(&'a self, tab_id: EntityId, note_path: Option<&Path>) -> Vec<&'a Proposal> {
        if let Some(pid) = self.note_tabs.get(&tab_id) {
            self.list.iter().filter(|p| &p.id == pid).collect()
        } else if let Some(path) = note_path {
            self.list.iter().filter(|p| p.matches_file(path)).collect()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn chosen_for_tab<'a>(&'a self, tab_id: EntityId, note_path: Option<&Path>) -> Option<&'a Proposal> {
        let mine = self.for_tab(tab_id, note_path);
        if let Some(id) = self.chosen.get(&tab_id)
            && let Some(found) = mine.iter().copied().find(|p| &p.id == id)
        {
            return Some(found);
        }
        mine.into_iter().next()
    }

    pub(crate) fn has_bar_for_tab(&self, tab_id: EntityId, note_path: Option<&Path>) -> bool {
        self.chosen_for_tab(tab_id, note_path).is_some()
    }

    pub(crate) fn drop_tab(&mut self, tab_id: EntityId, cx: &mut Context<Self>) {
        self.chosen.remove(&tab_id);
        self.note_tabs.remove(&tab_id);
        if self.active.as_ref().is_some_and(|a| a.tab_id == tab_id) {
            self.active = None;
            self.reject_menu = None;
            self.reject_menu_bounds.set(None);
            self.reason_popup = None;
            cx.notify();
        }
    }

    pub(crate) fn switch_tab_proposal(&mut self, tab_id: EntityId, note_path: Option<&Path>, delta: isize, cx: &mut Context<Self>) {
        let mine: Vec<String> = self
            .for_tab(tab_id, note_path)
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        if mine.len() <= 1 {
            return;
        }
        let cur = self
            .chosen
            .get(&tab_id)
            .and_then(|id| mine.iter().position(|x| x == id))
            .unwrap_or(0);
        let len = mine.len() as isize;
        let next = ((cur as isize + delta).rem_euclid(len)) as usize;
        if self.active.as_ref().is_some_and(|a| a.tab_id == tab_id) {
            self.active = None;
        }
        self.reject_menu = None;
        self.reject_menu_bounds.set(None);
        self.reason_popup = None;
        self.chosen.insert(tab_id, mine[next].clone());
        cx.notify();
    }

    pub(crate) fn select_for_tab(&mut self, tab_id: EntityId, proposal_id: String, cx: &mut Context<Self>) {
        self.chosen.insert(tab_id, proposal_id);
        self.menu_open = false;
        self.reject_menu = None;
        self.reject_menu_bounds.set(None);
        self.reason_popup = None;
        cx.notify();
    }

    pub(crate) fn enter_review(
        &mut self,
        tab_id: EntityId,
        note_path: Option<&Path>,
        note_text: &str,
        saved_anchor: Option<NavAnchor>,
        look: RowLook,
        proposal_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        let prop = self
            .for_tab(tab_id, note_path)
            .into_iter()
            .find(|p| p.id == proposal_id)
            .cloned()?;
        let prev = self
            .active
            .as_ref()
            .filter(|a| a.tab_id == tab_id && a.proposal_id == prop.id);
        let (render, scope) = prev.map_or(self.state.last_look, |a| (a.render, a.scope));
        let kept_anchor = prev.and_then(|a| a.saved_anchor.clone()).or(saved_anchor);
        let (before_unix, after_unix, revs, indexes) = if prop.kind == ProposalKind::Note {
            (String::new(), prop.text.clone(), Vec::new(), Vec::new())
        } else {
            let Ok(located) = proposals::locate_proposal(note_text, &prop) else {
                if self.active.as_ref().is_some_and(|a| a.tab_id == tab_id) {
                    self.active = None;
                    cx.notify();
                }
                return None;
            };
            let revs = edits::revisions(located.prepared.text(), &located.changes);
            (located.prepared.into_text(), located.after_unix, revs, located.indexes)
        };
        let max_at = if prop.kind == ProposalKind::Note {
            0
        } else {
            indexes.len().saturating_sub(1)
        };
        let at = prev.map_or(0, |a| a.at.min(max_at));
        let focus = prev.map_or_else(|| cx.focus_handle(), |a| a.focus.clone());
        let list = ListState::new(0, ListAlignment::Top, px(OVERDRAW)).measure_in_idle_frames();
        // The window's view draws the pane, so it is the one a glide draws again.
        let smooth = Rc::new(SmoothScroller::for_view(list.clone(), self.shell.entity_id()));
        let active = ActiveReview {
            tab_id,
            proposal_id: prop.id.clone(),
            note_path: prop.file.clone(),
            kind: prop.kind,
            render,
            scope,
            at,
            indexes,
            before_unix,
            after_unix,
            revs,
            saved_anchor: kept_anchor,
            focus: focus.clone(),
            bar_focus: None,
            list,
            scrollbar: Rc::default(),
            smooth,
            rail_height: Rc::new(Cell::new(0.0)),
            last_diagram_compiles: Cell::new(None),
            cache: RefCell::new(None),
        };
        active.sync_cache(&self.state, look);
        active.reveal_current();
        self.chosen.insert(tab_id, prop.id);
        self.active = Some(active);
        self.menu_open = false;
        cx.notify();
        Some(focus)
    }

    pub(crate) fn leave_review(&mut self, cx: &mut Context<Self>) -> Option<(EntityId, Option<NavAnchor>)> {
        self.reject_menu = None;
        self.reject_menu_bounds.set(None);
        self.reason_popup = None;
        let mut gone = self.active.take()?;
        cx.notify();
        Some((gone.tab_id, gone.saved_anchor.take()))
    }

    pub(crate) fn set_look(
        &mut self,
        render: Option<RenderKind>,
        scope: Option<ScopeKind>,
        look: RowLook,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &mut self.active else {
            return;
        };
        let next_render = render.unwrap_or(active.render);
        let next_scope = scope.unwrap_or(active.scope);
        if next_render == active.render && next_scope == active.scope {
            return;
        }
        active.render = next_render;
        active.scope = next_scope;
        self.state.last_look = (next_render, next_scope);
        active.sync_cache(&self.state, look);
        active.reveal_current();
        cx.notify();
    }

    pub(crate) fn go_change(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(active) = &mut self.active else {
            return;
        };
        let n = active.items().len();
        if n == 0 {
            return;
        }
        active.at = ((active.at as isize + delta).rem_euclid(n as isize)) as usize;
        active.reveal_current();
        cx.notify();
    }

    pub(crate) fn go_to_change(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(active) = &mut self.active else {
            return;
        };
        let n = active.items().len();
        if ix < n && active.at != ix {
            active.at = ix;
            active.reveal_current();
            cx.notify();
        }
    }

    pub(crate) fn stage_one(
        &mut self,
        verdict: Verdict,
        reason: Option<String>,
        keep: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let active = self.active.as_mut()?;
        if active.kind == ProposalKind::Note {
            return None;
        }
        let pid = active.proposal_id.clone();
        let (all_decided, next_at) = self.state.stage_one(
            &pid,
            &active.indexes,
            active.at,
            verdict,
            reason,
            keep,
        );
        active.at = next_at;
        let look = active.cache.borrow().as_ref().map(|cache| cache.look);
        if let Some(look) = look {
            active.sync_cache(&self.state, look);
        }
        active.reveal_current();
        cx.notify();
        all_decided.then_some(pid)
    }

    pub(crate) fn stage_all(
        &mut self,
        verdict: Verdict,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let active = self.active.as_ref()?;
        let pid = active.proposal_id.clone();
        let items = active.items().to_vec();
        self.state.stage_all(&pid, &items, verdict, note);
        cx.notify();
        Some(pid)
    }

    pub(crate) fn dismiss_stale(&mut self, id: &str, err: EditError, edit_ix: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let store = self.store.clone();
        let id_bg = id.to_owned();
        let id_ui = id.to_owned();
        let shell = self.shell.clone();
        let msg = review::stale(err, edit_ix);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    review::decide(&store, &id_bg, Decision::Failed(&msg), Feedback::default())
                })
                .await;
            let _ = this.update(cx, |p, cx| {
                p.busy = false;
                match res {
                    Ok(_) => {
                        p.state.forget(&id_ui);
                        p.refresh(cx);
                    }
                    Err(e) => {
                        let text = e.to_string();
                        cx.defer(move |cx| {
                            let _ = shell.update(cx, |s, cx| s.show_toast(text, false, cx));
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reads the store off the UI thread; the latest request wins.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    store.list_proposals(now()).map(|records| {
                        let list = proposals::waiting(&records, now());
                        let missing = super::missing_notes(
                            list.iter().filter(|p| p.kind == ProposalKind::Edit).map(|p| &p.file),
                        );
                        (list, missing)
                    })
                })
                .await;
            let _ = this.update(cx, |p, cx| match result {
                Ok((list, missing)) => {
                    if p.missing != missing {
                        p.missing = missing;
                        p.close_note_peek(cx);
                        cx.notify();
                    }
                    p.take(list, cx);
                }
                Err(error) => crate::log(&format!("AI proposals: {error}")),
            });
        }));
    }

    pub(crate) fn take(&mut self, list: Vec<Proposal>, cx: &mut Context<Self>) {
        let fresh: Vec<&Proposal> = match &self.seen {
            Some(seen) => list.iter().filter(|p| !seen.contains(&p.id)).collect(),
            None => Vec::new(),
        };
        let report = match fresh.as_slice() {
            [] => None,
            [one] if one.kind == ProposalKind::Note => {
                Some(tf!("{author} 提议新建《{name}》", author => one.author(), name => one.name))
            }
            [one] => Some(tf!("{author} 提议修改《{name}》", author => one.author(), name => one.name)),
            many => Some(tf!("收到 {} 条 AI 提议", many.len())),
        };
        let ids: HashSet<&str> = list.iter().map(|p| p.id.as_str()).collect();
        self.state.retain_ids(&ids);
        self.seen = Some(list.iter().map(|p| p.id.clone()).collect());
        if self.active.as_ref().is_some_and(|a| !ids.contains(a.proposal_id.as_str())) {
            self.active = None;
            self.reject_menu = None;
            self.reject_menu_bounds.set(None);
            self.reason_popup = None;
            self.toast(t("这条提议已被撤回或已处理").to_string(), cx);
        }
        let gone_tabs: Vec<EntityId> = self
            .note_tabs
            .iter()
            .filter(|(_, pid)| !ids.contains(pid.as_str()))
            .map(|(tid, _)| *tid)
            .collect();
        if !gone_tabs.is_empty() {
            for tid in &gone_tabs {
                self.note_tabs.remove(tid);
            }
            cx.defer(move |cx| {
                for handle in cx.windows() {
                    if let Some(wh) = handle.downcast::<Shell>() {
                        let _ = wh.update(cx, |shell, window, cx| {
                            shell.close_withdrawn_proposal_tabs(&gone_tabs, window, cx);
                        });
                        break;
                    }
                }
            });
        }
        if list != self.list {
            self.list = list;
            *self.bar_note.get_mut() = None;
            if self.list.is_empty() {
                self.menu_index = 0;
            } else {
                self.menu_index = self.menu_index.min(self.list.len() - 1);
            }
            self.close_note_peek(cx);
            cx.notify();
        }
        if let Some(message) = report {
            self.toast(message, cx);
        }
    }

    /// The rows changed: closes the note preview opened from one of them.
    fn close_note_peek(&self, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |s, cx| s.close_marks_peek(cx));
        });
    }

    fn toast(&self, message: String, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |s, cx| s.show_toast(message, false, cx));
        });
    }

    pub(crate) fn render_topbar_button(&self, shell: &Shell, _cx: &App) -> Option<AnyElement> {
        if shell.settings_panel.is_some() || self.list.is_empty() {
            return None;
        }
        let p = theme::palette();
        let count = self.list.len();
        let label = tf!("AI 提议（{count}）", count => count);
        let anchor = self.button_bounds.clone();
        let weak = self.shell.clone();
        let button = icons::standard_icon_box(
            "proposals-button",
            Icon::Spark,
            if self.menu_open { p.accent } else { p.muted },
        )
            .relative()
            .focusable()
            .track_focus(&self.button_focus)
            .border_1()
            .border_color(p.ink.opacity(0.0))
            .focus_visible(|s| s.border_color(p.accent))
            .cursor_pointer()
            .tooltip(Tooltip::text(label))
            .hover(|s| s.bg(p.hover))
            .active(|s| s.bg(p.pressed))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(key_shell(&weak, |s, ev, window, cx| {
                let mods = &ev.keystroke.modifiers;
                if !mods.control && !mods.alt && !mods.platform {
                    match ev.keystroke.key.as_str() {
                        "enter" | "space" => {
                            cx.stop_propagation();
                            s.toggle_proposals_menu(window, cx);
                        }
                        "escape" => {
                            cx.stop_propagation();
                            s.restore_focus(window, cx);
                        }
                        _ => {}
                    }
                }
            }))
            .on_click(click_shell(&weak, |s, window, cx| s.toggle_proposals_menu(window, cx)))
            .child(record_bounds(anchor, None))
            .child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .min_w(px(crate::shell_style::ui_scale().aimark_badge))
                    .h(px(crate::shell_style::ui_scale().aimark_badge))
                    .rounded(px(radius::PILL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(p.accent)
                    .text_color(p.paper)
                    .text_size(px(crate::shell_style::ui_scale().xs.size))
                    .font_features(tabular_nums())
                    .px(px(space::S1))
                    .child(count.to_string()),
            );
        Some(button.into_any_element())
    }

    pub(crate) fn render_overlay(&self, shell: &Shell, window: &Window, cx: &App) -> Option<AnyElement> {
        if self.menu_open {
            return self.render_menu_popover(shell, window, cx);
        }
        if self.reason_popup.is_some() {
            return self.render_reason_popup(window, cx);
        }
        if self.reject_menu.is_some() {
            return self.render_reject_menu(window, cx);
        }
        None
    }

    fn render_review_popup(
        &self,
        id: &'static str,
        anchor: Bounds<Pixels>,
        trigger_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
        bounds: impl IntoElement,
        max_w: f32,
        pad: (f32, f32),
        window: &Window,
        cx: &App,
        on_dismiss: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
        build: impl FnOnce(Stateful<gpui::Div>) -> Stateful<gpui::Div>,
    ) -> AnyElement {
        let (origin, width) = place_review_popup(anchor, max_w, window.viewport_size());
        let p = theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let weak = self.shell.clone();
        let surface = elevation::apply_depth(
            div()
                .id(id)
                .relative()
                .occlude()
                .w(width)
                .rounded(px(radius::MD))
                .px(px(pad.0))
                .py(px(pad.1))
                .bg(p.paper)
                .font(ui_font(cx))
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(p.ink),
            elevation::Elevation::L2,
            theme::current(),
        )
        .flex()
        .flex_col();
        let popup = build(
            surface
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation()),
        );
        // Last: a menu scrolls to its rows by their place among the children.
        let popup = with_shot_probe(popup, id)
        .on_mouse_down_out(move |ev: &gpui::MouseDownEvent, w, cx| {
            if trigger_cell.get().is_none_or(|b| !b.contains(&ev.position)) {
                let _ = weak.update(cx, |s, cx| {
                    if !s.is_over_marks_peek(ev.position, cx) {
                        on_dismiss(s, w, cx);
                    }
                });
            }
        })
        .child(bounds);
        mount_in_window(origin, elevation::z::FLOAT_MENU, popup)
    }

    fn render_reject_menu(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        let scope = self.reject_menu?;
        let trigger_cell = match scope {
            RejectScope::One => self.reject_one_bounds.clone(),
            RejectScope::All => self.reject_all_bounds.clone(),
        };
        let trigger = trigger_cell.get()?;
        let danger_soft = theme::palette().danger_soft;
        let weak = self.shell.clone();
        let (plain_label, reason_label) = match scope {
            RejectScope::One => (t("拒绝这处"), t("拒绝这处并说明…")),
            RejectScope::All => (t("全部拒绝"), t("全部拒绝并说明…")),
        };
        let row = |id: &'static str, label: &'static str, focused: bool| {
            MenuRow::new(id, label)
                .danger(true)
                .selected(focused, focused)
                .render()
                .hover(move |s| s.bg(danger_soft))
                .active(move |s| s.bg(danger_soft))
        };
        let focus = self.reject_menu_focus.clone();
        let ix = self.reject_menu_index;
        Some(self.render_review_popup(
            "proposal-reject-menu",
            trigger,
            trigger_cell,
            record_bounds(self.reject_menu_bounds.clone(), None),
            REJECT_MENU_W,
            (0.0, space::S1),
            window,
            cx,
            |s, _, cx| {
                s.close_proposals_popups(cx);
            },
            move |popup| {
                popup
                    .key_context("ProposalRejectMenu")
                    .track_focus(&focus)
                    .on_action(action_shell::<RejectMenuUp>(&weak, |s, _, cx| s.move_proposal_reject_menu(-1, cx)))
                    .on_action(action_shell::<RejectMenuDown>(&weak, |s, _, cx| s.move_proposal_reject_menu(1, cx)))
                    .on_action(action_shell::<RejectMenuConfirm>(&weak, |s, w, cx| s.confirm_proposal_reject_menu(w, cx)))
                    .on_action(action_shell::<RejectMenuClose>(&weak, |s, w, cx| s.escape_proposal_review(w, cx)))
                    .child(row("proposal-reject-plain", plain_label, ix == 0).on_click(click_shell(
                        &weak,
                        move |s, window, cx| {
                            s.close_proposals_popups(cx);
                            match scope {
                                RejectScope::One => s.decide_proposal_one(Verdict::Reject, None, false, window, cx),
                                RejectScope::All => s.decide_proposal_all(Verdict::Reject, None, window, cx),
                            }
                        },
                    )))
                    .child(row("proposal-reject-with-reason", reason_label, ix == 1).on_click(click_shell(
                        &weak,
                        move |s, window, cx| s.open_proposal_reason(scope, window, cx),
                    )))
            },
        ))
    }

    fn render_reason_popup(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        let popup_state = self.reason_popup.as_ref()?;
        let weak = self.shell.clone();
        let trigger_cell = match popup_state.scope {
            RejectScope::One => self.reject_one_bounds.clone(),
            RejectScope::All => self.reject_all_bounds.clone(),
        };
        let input = popup_state.input.clone();
        Some(self.render_review_popup(
            "proposal-reason-popup",
            popup_state.anchor,
            trigger_cell,
            record_bounds(popup_state.bounds.clone(), None),
            MENU_W,
            (space::S3, space::S3),
            window,
            cx,
            |s, window, cx| s.cancel_proposal_reason(window, cx),
            move |popup| {
                popup
                    .gap(px(space::S3))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(space::S2))
                            .child(
                                bar_btn_styled("proposal-reason-cancel", t("取消"), BarBtnTone::Secondary, crate::shell_style::ui_scale().control_h, false, false)
                                    .on_click(click_shell(&weak, |s, window, cx| s.cancel_proposal_reason(window, cx))),
                            )
                            .child(
                                bar_btn_styled("proposal-reason-submit", t("确定"), BarBtnTone::Primary, crate::shell_style::ui_scale().control_h, false, false)
                                    .on_click(click_shell(&weak, |s, window, cx| s.submit_proposal_reason(window, cx))),
                            ),
                    )
            },
        ))
    }

    pub(crate) fn render_menu_popover(&self, shell: &Shell, window: &Window, cx: &App) -> Option<AnyElement> {
        if !self.menu_open || self.list.is_empty() {
            return None;
        }
        let trigger = self.button_bounds.get()?;
        let max_h = (window.viewport_size().height * 0.7).min(px(MENU_MAX_H));
        let p = theme::palette();
        let (xs, sm, md) = (crate::shell_style::ui_scale().xs, crate::shell_style::ui_scale().sm, crate::shell_style::ui_scale().md);
        let weak = self.shell.clone();
        let mut rows = Vec::with_capacity(self.list.len());
        for (ix, prop) in self.list.iter().enumerate() {
            let pid = prop.id.clone();
            let sub = tf!("{}：{}", prop.author(), prop.summary);
            let focused = ix == self.menu_index;
            let key = format!("proposal-menu-item:{pid}");
            let (peek, peek_open) = (prop.kind == ProposalKind::Edit && !self.missing.contains(&prop.file))
                .then(|| shell.marks_note_peek(self.shell.entity_id(), &key, &prop.file, &self.menu_bounds, cx))
                .flatten()
                .map_or((None, false), |(row, open)| (Some(row), open));
            rows.push(
                div()
                    .debug_selector(|| key.clone())
                    .id(SharedString::from(key))
                    .relative()
                    .when(peek_open, |d| d.bg(p.hover))
                    .when_some(peek, |d, row| row.follow(d))
                    .flex_none()
                    .px(px(space::S2))
                    .py(px(space::S2))
                    .gap(px(space::INSET_HAIR))
                    .rounded(px(radius::SM))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .when(focused, |d| d.bg(p.hover).child(keys::row_focus_ring_el()))
                    .hover(|s| s.bg(p.hover))
                    .active(|s| s.bg(p.pressed))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .map(|row| {
                        if prop.kind == ProposalKind::Edit {
                            let shell = weak.clone();
                            on_open_click(row, move |ev, w, cx| {
                                let _ = shell.update(cx, |s, cx| s.open_proposal_by_id(&pid, OpenDisposition::of_click(ev), w, cx));
                            })
                        } else {
                            row.on_click(click_shell(&weak, move |s, w, cx| s.open_proposal_by_id(&pid, OpenDisposition::Default, w, cx)))
                        }
                    })
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_weight(md.weight_strong)
                            .child(prop.name.clone()),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .text_color(p.muted)
                            .child(sub),
                    ),
            );
        }
        let count_str = self.list.len().to_string();
        let focus = self.menu_focus.clone();
        let scroll = self.menu_scroll.clone();
        Some(self.render_review_popup(
            "proposals-menu",
            trigger,
            self.button_bounds.clone(),
            record_scroll_bounds(self.menu_bounds.clone(), self.menu_scroll.clone()),
            MENU_W,
            (space::S2, space::S2),
            window,
            cx,
            |s, w, cx| s.close_proposals_menu(false, w, cx),
            move |popup| {
                popup
                    .key_context("ProposalsMenu")
                    .track_focus(&focus)
                    .track_scroll(&scroll)
                    .max_h(max_h)
                    .overflow_y_scroll()
                    .gap(px(space::S1))
                    .on_action(action_shell::<ProposalsMenuUp>(&weak, |s, _, cx| s.move_proposals_menu(-1, None, cx)))
                    .on_action(action_shell::<ProposalsMenuDown>(&weak, |s, _, cx| s.move_proposals_menu(1, None, cx)))
                    .on_action(action_shell::<ProposalsMenuPageUp>(&weak, |s, _, cx| s.move_proposals_menu(-5, None, cx)))
                    .on_action(action_shell::<ProposalsMenuPageDown>(&weak, |s, _, cx| s.move_proposals_menu(5, None, cx)))
                    .on_action(action_shell::<ProposalsMenuHome>(&weak, |s, _, cx| s.move_proposals_menu(0, Some(false), cx)))
                    .on_action(action_shell::<ProposalsMenuEnd>(&weak, |s, _, cx| s.move_proposals_menu(0, Some(true), cx)))
                    .on_action(action_shell::<ProposalsMenuConfirm>(&weak, |s, w, cx| s.confirm_proposals_menu(OpenDisposition::Default, w, cx)))
                    .on_action(action_shell::<ProposalsMenuOpenNewTab>(&weak, |s, w, cx| s.confirm_proposals_menu(OpenDisposition::NewTab, w, cx)))
                    .on_action(action_shell::<ProposalsMenuClose>(&weak, |s, w, cx| s.close_proposals_menu(true, w, cx)))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(space::S2))
                            .pb(px(space::S1))
                            .border_b_1()
                            .border_color(p.line)
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .text_color(p.muted)
                            .child(t("AI 提议"))
                            .child(div().font_features(tabular_nums()).child(count_str)),
                    )
                    .children(rows)
                    .child(crate::smooth_scroll::wheel_for_handle("proposals-menu-smooth", scroll, None))
            },
        ))
    }

    /// Whether `prop` still fits the note in `ed`, and whether the note has unsaved changes:
    /// looked up again only when the note's text or the proposals changed (`take`).
    fn bar_note(&self, tab_id: EntityId, prop: &Proposal, ed: &Editor, cx: &App) -> (Option<(EditError, usize)>, bool) {
        let text = ed.text_key(cx);
        let mut kept = self.bar_note.borrow_mut();
        if let Some(note) = kept.as_ref().filter(|n| n.tab_id == tab_id && n.proposal_id == prop.id && n.text == text) {
            return (note.stale.clone(), note.changed);
        }
        let stale = (prop.kind == ProposalKind::Edit)
            .then(|| proposals::locate_proposal(&ed.note_text(), prop).err())
            .flatten();
        let changed = ed.has_changes();
        *kept = Some(BarNote { tab_id, proposal_id: prop.id.clone(), text, stale: stale.clone(), changed });
        (stale, changed)
    }

    pub(crate) fn render_bar(
        &self,
        tab_id: EntityId,
        note_path: Option<&Path>,
        ed: &Editor,
        insets: ChromeInsets,
        cx: &App,
    ) -> Option<AnyElement> {
        let mine = self.for_tab(tab_id, note_path);
        let prop = self.chosen_for_tab(tab_id, note_path)?;
        let p = theme::palette();
        let pp = theme::proposal_palette();
        let sm = crate::shell_style::ui_scale().sm;
        let md = crate::shell_style::ui_scale().md;
        let weak = self.shell.clone();
        let left_clear = insets.left_toggle_clear.max(insets.left_overlay_w + space::S3).max(space::S3);
        let right_clear = insets.right_toggle_clear.max(insets.right_overlay_w + space::S3).max(space::S3);

        let (stale_err, dirty) = self.bar_note(tab_id, prop, ed, cx);
        let shown = self.active.as_ref().filter(|a| a.tab_id == tab_id && a.proposal_id == prop.id);

        let verb = if prop.kind == ProposalKind::Note {
            t(" 提议新建这篇笔记：")
        } else if stale_err.is_some() {
            t(" 的提议与笔记当前内容对不上：")
        } else {
            t(" 提议修改：")
        };
        let summary_text = match &stale_err {
            Some((_, ix)) => tf!("第 {} 处修改的原文已改变", ix + 1),
            None => prop.summary.clone(),
        };

        let mut head = div()
            .flex()
            .items_center()
            .gap(px(space::S2))
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(SUMMARY_MIN_W))
                    .flex()
                    .items_center()
                    .gap(px(space::INSET_HAIR))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .mr(px(space::S1))
                            .flex()
                            .items_center()
                            .child(icons::icon(
                                Icon::Spark,
                                icons::STANDARD_GLYPH,
                                if stale_err.is_some() { p.danger } else { p.accent },
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_weight(md.weight_strong)
                            .child(prop.author()),
                    )
                    .child(div().flex_none().text_color(p.muted).child(verb))
                    .child(
                        div()
                            .id("proposal-bar-summary")
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(stale_err.is_some(), |d| d.text_color(p.danger))
                            .tooltip(Tooltip::text(prop.summary.clone()))
                            .child(summary_text),
                    ),
            );

        if mine.len() > 1 {
            let at = mine.iter().position(|x| x.id == prop.id).unwrap_or(0);
            let prev_focused = shown.is_some_and(|s| s.bar_focus == Some(ReviewFocus::PrevProposal));
            let next_focused = shown.is_some_and(|s| s.bar_focus == Some(ReviewFocus::NextProposal));
            head = head.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(space::S1))
                    .child(
                        bar_icon_btn("proposal-prev-prop", Icon::ChevronLeft, t("上一条提议"), false, prev_focused)
                            .on_click(click_shell(&weak, |s, window, cx| s.switch_review_proposal(-1, None, window, cx))),
                    )
                    .child(
                        div()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .text_color(p.muted)
                            .font_features(tabular_nums())
                            .child(format!("{} / {}", at + 1, mine.len())),
                    )
                    .child(
                        bar_icon_btn("proposal-next-prop", Icon::ChevronRight, t("下一条提议"), false, next_focused)
                            .on_click(click_shell(&weak, |s, window, cx| s.switch_review_proposal(1, None, window, cx))),
                    ),
            );
        }

        let mut ends = div().flex_none().flex().items_center().gap(px(space::S2));
        if let Some((err, ix)) = stale_err {
            let pid = prop.id.clone();
            let pid_key = pid.clone();
            let err_key = err.clone();
            ends = ends.child(
                bar_btn_styled("proposal-dismiss-stale", t("关闭提议"), BarBtnTone::DangerSecondary, crate::shell_style::ui_scale().row_h, self.busy, false)
                    .focusable()
                    .track_focus(&self.bar_enter_focus)
                    .focus_visible(|s| s.border_color(p.accent))
                    .when(!self.busy, |d| {
                        d.on_key_down(key_shell(&weak, move |s, ev, w, cx| {
                            if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.platform && !ev.keystroke.modifiers.alt
                                && matches!(ev.keystroke.key.as_str(), "enter" | "space")
                            {
                                cx.stop_propagation();
                                s.dismiss_stale_proposal(&pid_key, err_key.clone(), ix, cx);
                                s.restore_focus(w, cx);
                            }
                        }))
                        .on_click(click_shell(&weak, move |s, _, cx| {
                            s.dismiss_stale_proposal(&pid, err.clone(), ix, cx);
                        }))
                    }),
            );
        } else if let Some(shown) = shown {
            let items = shown.items();
            let done = self.state.decided_count(&prop.id, items);
            ends = ends
                .child(
                    div()
                        .min_w(px(PROGRESS_MIN_W))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .font_features(tabular_nums())
                        .child(tf!("已决定 {done} / {count}", done => done, count => items.len())),
                )
                .child(
                    bar_btn("proposal-exit-review", t("退出审阅"), false, false, false, shown.bar_focus == Some(ReviewFocus::ExitReview))
                        .tooltip(Tooltip::text(t("回到笔记；已做的决定会保留")))
                        .on_click(click_shell(&weak, |s, window, cx| {
                            s.leave_proposal_review(window, cx);
                        })),
                );
        } else {
            let pid = prop.id.clone();
            let pid_key = pid.clone();
            ends = ends.child(
                bar_btn("proposal-enter-review", t("审阅"), true, false, false, false)
                    .focusable()
                    .track_focus(&self.bar_enter_focus)
                    .focus_visible(|s| s.border_color(p.accent))
                    .on_key_down(key_shell(&weak, move |s, ev, window, cx| {
                        let m = &ev.keystroke.modifiers;
                        if !m.control && !m.alt && !m.platform {
                            match ev.keystroke.key.as_str() {
                                "enter" | "space" => {
                                    cx.stop_propagation();
                                    s.enter_proposal_review(&pid_key, window, cx);
                                }
                                "escape" => {
                                    cx.stop_propagation();
                                    s.restore_focus(window, cx);
                                }
                                _ => {}
                            }
                        }
                    }))
                    .on_click(click_shell(&weak, move |s, window, cx| {
                        s.enter_proposal_review(&pid, window, cx);
                    })),
            );
        }
        head = head.child(ends);

        let mut bar = div()
            .id("proposal-bar")
            .relative()
            .font(ui_font(cx))
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .text_color(p.ink)
            .flex_none()
            .w_full()
            .min_h(px(crate::shell_style::ui_scale().topbar_h))
            .pl(px(left_clear))
            .pr(px(right_clear))
            .py(px(space::S2))
            .bg(pp.bar_bg)
            .border_b_1()
            .border_color(pp.bar_border)
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(space::S2))
            .child(head);
        bar = with_shot_probe(bar, "proposal-bar");

        if let Some(shown) = shown {
            let single = shown.kind == ProposalKind::Note;
            let items = shown.items();
            let n = items.len();
            let here_ix = items.get(shown.at).copied().unwrap_or(0);
            let here_state = ChangeState::from(self.state.decision_for(&prop.id, here_ix));
            let reason = self.state.reason_for(&prop.id, here_ix);
            let own = prop.kind == ProposalKind::Edit && dirty;

            let bf = shown.bar_focus;
            let render_seg = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(space::S1))
                .p(px(space::INSET_HAIR))
                .rounded(px(radius::SM))
                .bg(pp.segment_bg)
                .child(
                    seg_btn("proposal-look-rendered", t("渲染"), shown.render == RenderKind::Rendered, false, bf == Some(ReviewFocus::LookRendered))
                        .on_click(click_shell(&weak, |s, _, cx| {
                            s.set_proposal_look(Some(RenderKind::Rendered), None, cx);
                        })),
                )
                .child(
                    seg_btn("proposal-look-source", t("源码"), shown.render == RenderKind::Source, false, bf == Some(ReviewFocus::LookSource))
                        .on_click(click_shell(&weak, |s, _, cx| {
                            s.set_proposal_look(Some(RenderKind::Source), None, cx);
                        })),
                );

            let scope_active = if single { ScopeKind::Full } else { shown.scope };
            let scope_seg = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(space::S1))
                .p(px(space::INSET_HAIR))
                .rounded(px(radius::SM))
                .bg(pp.segment_bg)
                .child(
                    seg_btn("proposal-scope-full", t("全文"), scope_active == ScopeKind::Full, single, !single && bf == Some(ReviewFocus::ScopeFull))
                        .on_click(click_shell(&weak, |s, _, cx| {
                            s.set_proposal_look(None, Some(ScopeKind::Full), cx);
                        })),
                )
                .child(
                    seg_btn("proposal-scope-changes", t("仅改动"), scope_active == ScopeKind::Changes, single, !single && bf == Some(ReviewFocus::ScopeChanges))
                        .on_click(click_shell(&weak, |s, _, cx| {
                            s.set_proposal_look(None, Some(ScopeKind::Changes), cx);
                        })),
                );

            let accept_one_tone = if here_state == ChangeState::Accepted {
                BarBtnTone::Accepted
            } else {
                BarBtnTone::Secondary
            };
            let mut accept_one = bar_btn_styled(
                "proposal-accept-one",
                t("接受这处"),
                accept_one_tone,
                crate::shell_style::ui_scale().row_h,
                single || self.busy,
                !single && !self.busy && bf == Some(ReviewFocus::AcceptOne),
            );
            if !single && !self.busy {
                accept_one = accept_one.on_click(click_shell(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Accept, None, false, window, cx);
                }));
            }

            let reject_one_tone = if here_state == ChangeState::Rejected {
                BarBtnTone::Rejected
            } else {
                BarBtnTone::Secondary
            };
            let mut reject_one = bar_btn_styled(
                "proposal-reject-one",
                t("拒绝这处"),
                reject_one_tone,
                crate::shell_style::ui_scale().row_h,
                single || self.busy,
                !single && !self.busy && bf == Some(ReviewFocus::RejectOne),
            );
            if here_state == ChangeState::Rejected
                && let Some(r) = reason
            {
                reject_one = reject_one.tooltip(Tooltip::text(tf!("理由：{r}", r => r)));
            }
            if !single && !self.busy {
                reject_one = reject_one.on_click(click_shell(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Reject, None, false, window, cx);
                }));
            }

            let divider = || div().flex_none().w(px(1.0)).h(px(space::S4)).bg(p.line);

            let one_group = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(space::S1))
                .child(
                    bar_icon_btn("proposal-prev-change", Icon::ChevronLeft, t("上一处修改"), single || n < 2, !single && n >= 2 && bf == Some(ReviewFocus::PrevChange))
                        .when(!single && n >= 2, |d| {
                            d.on_click(click_shell(&weak, |s, _, cx| s.go_proposal_change(-1, cx)))
                        }),
                )
                .child(
                    div()
                        .min_w(px(COUNT_MIN_W))
                        .flex()
                        .justify_center()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .font_features(tabular_nums())
                        .child(tf!("第 {} / {} 处", shown.at + 1, n)),
                )
                .child(
                    bar_icon_btn("proposal-next-change", Icon::ChevronRight, t("下一处修改"), single || n < 2, !single && n >= 2 && bf == Some(ReviewFocus::NextChange))
                        .when(!single && n >= 2, |d| {
                            d.on_click(click_shell(&weak, |s, _, cx| s.go_proposal_change(1, cx)))
                        }),
                )
                .child(accept_one)
                .child(reject_one)
                .child(
                    more_btn("proposal-reject-one-more", t("拒绝这处的选项"), single || self.busy, !single && !self.busy && bf == Some(ReviewFocus::RejectOneMore))
                        .child(record_bounds(self.reject_one_bounds.clone(), None))
                        .when(!single && !self.busy, |d| {
                            d.on_click(click_shell(&weak, |s, window, cx| {
                                s.toggle_proposal_reject_menu(RejectScope::One, window, cx);
                            }))
                        }),
                );

            let all_group = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(space::S1))
                .child(
                    bar_btn_styled(
                        "proposal-accept-all",
                        t("全部接受"),
                        BarBtnTone::Primary,
                        crate::shell_style::ui_scale().row_h,
                        self.busy,
                        !self.busy && bf == Some(ReviewFocus::AcceptAll),
                    )
                    .tooltip(Tooltip::text(if own {
                        t("笔记有未保存的修改：接受的修改写入草稿，按 Ctrl+S 一起保存")
                    } else {
                        t("写入全部修改并结束审阅")
                    }))
                    .when(!self.busy, |d| {
                        d.on_click(click_shell(&weak, |s, window, cx| {
                            s.decide_proposal_all(Verdict::Accept, None, window, cx);
                        }))
                    }),
                )
                .child(
                    bar_btn_styled(
                        "proposal-reject-all",
                        t("全部拒绝"),
                        BarBtnTone::DangerSecondary,
                        crate::shell_style::ui_scale().row_h,
                        self.busy,
                        !self.busy && bf == Some(ReviewFocus::RejectAll),
                    )
                    .tooltip(Tooltip::text(t("拒绝全部修改并结束审阅")))
                    .when(!self.busy, |d| {
                        d.on_click(click_shell(&weak, |s, window, cx| {
                            s.decide_proposal_all(Verdict::Reject, None, window, cx);
                        }))
                    }),
                )
                .child(
                    more_btn("proposal-reject-all-more", t("全部拒绝的选项"), self.busy, !self.busy && bf == Some(ReviewFocus::RejectAllMore))
                        .child(record_bounds(self.reject_all_bounds.clone(), None))
                        .when(!self.busy, |d| {
                            d.on_click(click_shell(&weak, |s, window, cx| {
                                s.toggle_proposal_reject_menu(RejectScope::All, window, cx);
                            }))
                        }),
                );

            let tools = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::S2))
                .child(render_seg)
                .child(scope_seg)
                .child(div().flex_1())
                .child(one_group)
                .child(divider())
                .child(all_group);
            bar = bar.child(tools);
        }

        Some(bar.into_any_element())
    }

    pub(crate) fn remeasure_active_list(&self) {
        if let Some(active) = &self.active {
            // Combine editor invalidations with width and diagram changes at prepaint.
            active.last_diagram_compiles.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn characterize_review_popups_placement_and_stepping() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Proposal list / reason popup (320 px) and rejection menu (200 px): right-aligned, 4 px below.
        assert_eq!(place_review_popup(b(920.0, 8.0, 28.0, 28.0), MENU_W, vp), (point(px(628.0), px(40.0)), px(320.0)));
        assert_eq!(
            place_review_popup(b(920.0, 8.0, 28.0, 28.0), REJECT_MENU_W, vp),
            (point(px(748.0), px(40.0)), px(200.0))
        );

        // Near bottom edge: starts 4 px below trigger and relies on GPUI window-margin snapping.
        assert_eq!(place_review_popup(b(920.0, 740.0, 28.0, 28.0), MENU_W, vp), (point(px(628.0), px(772.0)), px(320.0)));

        // Near left and right window edges: clamped inside 8 px margin; narrow window shrinks width.
        assert_eq!(place_review_popup(b(40.0, 8.0, 28.0, 28.0), MENU_W, vp), (point(px(8.0), px(40.0)), px(320.0)));
        assert_eq!(
            place_review_popup(b(980.0, 8.0, 28.0, 28.0), REJECT_MENU_W, vp),
            (point(px(792.0), px(40.0)), px(200.0))
        );
        assert_eq!(
            place_review_popup(b(220.0, 8.0, 28.0, 28.0), MENU_W, size(px(260.0), px(800.0))),
            (point(px(8.0), px(40.0)), px(244.0))
        );

        // Proposal menu stepping: empty, single, ±1 wrap, ±5 page clamp, Home/End edges.
        assert_eq!(step_proposals_menu(0, 0, 1, None), None);
        assert_eq!(step_proposals_menu(0, 0, 0, Some(true)), None);
        assert_eq!(step_proposals_menu(1, 0, 1, None), Some(0));
        assert_eq!(step_proposals_menu(1, 0, -1, None), Some(0));
        assert_eq!(step_proposals_menu(4, 0, -1, None), Some(3));
        assert_eq!(step_proposals_menu(4, 3, 1, None), Some(0));
        assert_eq!(step_proposals_menu(4, 1, 5, None), Some(3));
        assert_eq!(step_proposals_menu(4, 2, -5, None), Some(0));
        assert_eq!(step_proposals_menu(4, 2, 0, Some(false)), Some(0));
        assert_eq!(step_proposals_menu(4, 1, 0, Some(true)), Some(3));

        // Reject menu stepping: 2-item wrap in both directions.
        assert_eq!(step_reject_menu(0, 1), 1);
        assert_eq!(step_reject_menu(1, 1), 0);
        assert_eq!(step_reject_menu(0, -1), 1);
        assert_eq!(step_reject_menu(1, -1), 0);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_review_popups_window_geometry_keys_focus_and_click_away() {
        use gpui::Modifiers;

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-review-popups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Note.md");
        std::fs::write(&note, "# Title\n\nAlpha line.\n\nBeta line.\n").unwrap();

        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        let make_edit = |summary: &str, edits: serde_json::Value| {
            store
                .create_proposal(
                    serde_json::json!({
                        "kind": "edit",
                        "client": "claude-code",
                        "summary": summary,
                        "file": note,
                        "note": "Notes/Note.md",
                        "edits": edits,
                    }),
                    now(),
                )
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let p1 = make_edit(
            "two edits",
            serde_json::json!([
                {"old_text": "Alpha line.", "new_text": "Alpha revised."},
                {"old_text": "Beta line.", "new_text": "Beta revised."}
            ]),
        );
        let _p2 = make_edit("second", serde_json::json!([{"old_text": "Alpha line.", "new_text": "A2."}]));
        let _p3 = make_edit("third", serde_json::json!([{"old_text": "Beta line.", "new_text": "B3."}]));
        let waiting = proposals::waiting(&store.list_proposals(now()).unwrap(), now());
        assert_eq!(waiting.len(), 3);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::aimarks::bind_keys(cx);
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
        let waiting_cl = waiting.clone();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_note_link(note.clone(), None, w, cx);
                s.ai_marks.watcher = None;
                s.ai_marks.store = store_cl.clone();
                s.ai_marks.proposals.update(cx, |p, cx| {
                    p.set_store(store_cl, cx);
                    p.take(waiting_cl, cx);
                });
            });
        });
        vcx.run_until_parked();

        // 1) Proposal list menu: right-aligned 4 px below topbar button; menu_focus holds focus.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposals_menu(w, cx)));
        vcx.run_until_parked();
        let (btn_b, menu_b) = vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(p.is_menu_open());
            assert!(p.menu_focus.is_focused(w));
            (p.button_bounds.get().unwrap(), p.menu_bounds.get().expect("proposals menu painted"))
        });
        let round_px = |v: Pixels| px(f32::from(v).round());
        assert_eq!(menu_b.size.width, px(MENU_W));
        assert_eq!(menu_b.top(), round_px(btn_b.bottom() + px(space::S1)));
        assert_eq!(
            menu_b.left(),
            round_px((btn_b.right() - px(MENU_W)).clamp(px(8.0), px(1000.0 - MENU_W - 8.0)))
        );

        // Wrapping Up/Down/Tab/Shift-Tab, clamped PageDown/PageUp, and Home/End.
        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 2);
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 0);
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 1);
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 0);
        vcx.simulate_keystrokes("pagedown");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 2);
        vcx.simulate_keystrokes("pageup");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 0);
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 2);
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_index), 0);

        // Long proposal list caps height at MENU_MAX_H (420 px) and snaps inside a short window.
        let many: Vec<Proposal> = (0..15)
            .map(|i| {
                let mut cp = waiting[0].clone();
                cp.id = format!("long-{i}");
                cp
            })
            .collect();
        vcx.update(|_, cx| {
            let props = shell.read(cx).ai_marks.proposals.clone();
            props.update(cx, |p, cx| p.take(many, cx));
        });
        vcx.run_until_parked();
        let tall_h = vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_bounds.get().unwrap().size.height);
        assert_eq!(tall_h, px(MENU_MAX_H));
        // The keys bring the chosen row into view: the last one at the end of the list.
        vcx.simulate_keystrokes("end");
        vcx.run_until_parked();
        let menu_b = vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_bounds.get().unwrap());
        let last_b = vcx.debug_bounds("proposal-menu-item:long-14").expect("the last row was painted");
        assert!(last_b.top() > menu_b.top() && last_b.bottom() <= menu_b.bottom() + px(0.5));
        vcx.simulate_keystrokes("home");
        vcx.run_until_parked();
        let first_b = vcx.debug_bounds("proposal-menu-item:long-0").expect("the first row was painted");
        assert!(first_b.top() > menu_b.top() + px(space::S4), "the heading shows above the first row");
        vcx.simulate_resize(size(px(1000.0), px(400.0)));
        vcx.run_until_parked();
        let short_b = vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).menu_bounds.get().unwrap());
        assert!(short_b.top() >= px(8.0));
        assert!(short_b.bottom() <= px(392.0));

        // Restore 3 proposals and window size; test Escape and outside click dismissal, then Enter to review p1.
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.update(|_, cx| {
            let props = shell.read(cx).ai_marks.proposals.clone();
            props.update(cx, |p, cx| p.take(waiting.clone(), cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).is_menu_open()));

        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposals_menu(w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_down(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).is_menu_open()));

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.proposals.update(cx, |p, cx| {
                    p.set_menu_open(true, cx);
                    p.menu_index = p.list.iter().position(|x| x.id == p1).unwrap();
                });
                let fh = s.ai_marks.proposals.read(cx).menu_focus_handle();
                w.focus(&fh, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).active.is_some()));

        // 2) Rejection choices menu: right-aligned 4 px below trigger, 200x64 px; Up/Down/Tab/Escape/click-away.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposal_reject_menu(RejectScope::One, w, cx)));
        vcx.run_until_parked();
        let (trig_b, rej_b) = vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(matches!(p.reject_menu, Some(RejectScope::One)));
            assert!(p.reject_menu_focus.is_focused(w));
            (p.reject_one_bounds.get().unwrap(), p.reject_menu_bounds.get().expect("reject menu painted"))
        });
        assert_eq!(rej_b.size, size(px(REJECT_MENU_W), px(crate::shell_style::ui_scale().row_h * 2.0 + space::S1 * 2.0)));
        assert_eq!(rej_b.top(), round_px(trig_b.bottom() + px(space::S1)));
        assert_eq!(
            rej_b.left(),
            round_px((trig_b.right() - px(REJECT_MENU_W)).clamp(px(8.0), px(1000.0 - REJECT_MENU_W - 8.0)))
        );

        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reject_menu_index), 1);
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reject_menu_index), 0);
        vcx.simulate_keystrokes("tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reject_menu_index), 1);
        vcx.simulate_keystrokes("shift-tab");
        assert_eq!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reject_menu_index), 0);

        // Escape closes choices menu and returns focus to ActiveReview.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(p.reject_menu.is_none());
            assert!(p.active.as_ref().unwrap().focus.is_focused(w));
        });

        // Outside click dismisses choices menu; Enter on choice 1 opens reason popup.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposal_reject_menu(RejectScope::One, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_down(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reject_menu.is_none()));

        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposal_reject_menu(RejectScope::One, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        // 3) Rejection reason popup: right-aligned 4 px below trigger, 320 px wide; input holds focus.
        let reason_b = vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(p.reject_menu.is_none());
            let rp = p.reason_popup.as_ref().expect("reason popup open");
            assert!(rp.input.read(cx).focus.is_focused(w));
            rp.bounds.get().expect("reason popup painted")
        });
        assert_eq!(reason_b.size.width, px(MENU_W));
        assert_eq!(reason_b.top(), round_px(trig_b.bottom() + px(space::S1)));
        assert_eq!(
            reason_b.left(),
            round_px((trig_b.right() - px(MENU_W)).clamp(px(8.0), px(1000.0 - MENU_W - 8.0)))
        );

        // Escape cancels reason popup and returns focus to ActiveReview without staging rejection.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(p.reason_popup.is_none());
            assert!(p.active.as_ref().unwrap().focus.is_focused(w));
            assert_eq!(p.state.reason_for(&p1, 0), None);
        });

        // Outside click cancels reason popup; typing + Enter submits rejection reason and returns focus.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_proposal_reason(RejectScope::One, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_mouse_down(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(point(px(40.0), px(300.0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).reason_popup.is_none()));

        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_proposal_reason(RejectScope::One, w, cx)));
        vcx.run_until_parked();
        vcx.simulate_input("needs citation");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            assert!(p.reason_popup.is_none());
            assert!(p.active.as_ref().unwrap().focus.is_focused(w));
            assert_eq!(p.state.reason_for(&p1, 0), Some("needs citation"));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A window with a note open that holds `text` and has one waiting proposal
    /// for each of `proposals`: the old and the new text of its edits.
    #[cfg(feature = "shot")]
    fn note_with_proposals<'a>(
        cx: &'a mut gpui::TestAppContext,
        dir: &Path,
        text: &str,
        proposals: &[&[(&str, &str)]],
    ) -> (Entity<Shell>, &'a mut gpui::VisualTestContext, PathBuf) {
        let _ = std::fs::remove_dir_all(dir);
        let lib = dir.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Note.md");
        std::fs::write(&note, text).unwrap();
        let store = Store::new(dir.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        for edits in proposals {
            let edits: Vec<serde_json::Value> = edits
                .iter()
                .map(|(old, new)| serde_json::json!({"old_text": old, "new_text": new}))
                .collect();
            let proposal = serde_json::json!({
                "kind": "edit",
                "client": "claude-code",
                "summary": "a change",
                "file": note,
                "note": "Notes/Note.md",
                "edits": edits,
            });
            store.create_proposal(proposal, now()).unwrap();
        }
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::aimarks::bind_keys(cx);
        });
        let style = crate::editor::state_tests::test_style();
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_note_link(note.clone(), None, w, cx);
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.ai_marks.proposals.update(cx, |p, cx| p.set_store(store, cx));
            });
        });
        vcx.run_until_parked();
        (shell, vcx, note)
    }

    #[cfg(feature = "shot")]
    #[test]
    fn accepting_a_review_writes_the_reviewed_note_once() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-review-write-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, note) = note_with_proposals(
            &mut cx,
            &dir,
            "\u{feff}a\r\nb\nc\n",
            &[&[("a\nb\nc", "a\nb\nX\nc")]],
        );
        enter_review(&shell, vcx, 0);
        let id = vcx.update(|w, cx| shell.update(cx, |s, cx| {
            let id = s.ai_marks.proposals.read(cx).list()[0].id.clone();
            s.decide_proposal_all(Verdict::Accept, None, w, cx);
            id
        }));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let queue = &shell.read(cx).tree_queue;
            assert!(!queue.is_busy());
            assert_eq!(queue.note_writes, 1);
        });
        assert_eq!(std::fs::read(note).unwrap(), b"\xef\xbb\xbfa\r\nb\nX\r\nc\n");
        let proposal = Store::new(dir.join("ai")).get_proposal(&id).unwrap().unwrap();
        assert_eq!(proposal["status"], "accepted");
        assert_eq!(proposal["saved"], true);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_arrows_of_the_bar_open_a_review_only_from_a_review() {
        use crate::modes::Mode;
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-arrows-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "# Title\n\nAlpha line.\n\nBeta line.\n",
            &[&[("Alpha line.", "Alpha revised.")], &[("Beta line.", "Beta revised.")]],
        );
        // The proposal the bar shows, the one under review, and whether the note is in Source mode.
        let state = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let s = shell.read(cx);
                let editor = s.editor().unwrap();
                let ed = editor.read(cx);
                let p = s.ai_marks.proposals.read(cx);
                let mine: Vec<&str> =
                    p.for_tab(editor.entity_id(), Some(&ed.file)).into_iter().map(|p| p.id.as_str()).collect();
                let place = |id: &str| mine.iter().position(|x| *x == id);
                assert_eq!(mine.len(), 2);
                let shown = p.chosen_for_tab(editor.entity_id(), Some(&ed.file)).and_then(|p| place(&p.id));
                let reviewed = p.active.as_ref().and_then(|a| place(&a.proposal_id));
                (shown, reviewed, ed.modes.is_source())
            })
        };
        let switch = |vcx: &mut gpui::VisualTestContext, delta: isize| {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.switch_review_proposal(delta, None, w, cx)));
            vcx.run_until_parked();
        };

        vcx.update(|w, cx| {
            let editor = shell.read(cx).editor().unwrap().clone();
            editor.update(cx, |ed, cx| ed.set_mode(Mode::Source, w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(state(vcx), (Some(0), None, true));
        switch(vcx, 1);
        assert_eq!(state(vcx), (Some(1), None, true));
        switch(vcx, -1);
        assert_eq!(state(vcx), (Some(0), None, true));

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let editor = s.editor().unwrap().clone();
                let file = editor.read(cx).file.clone();
                let id = {
                    let p = s.ai_marks.proposals.read(cx);
                    p.chosen_for_tab(editor.entity_id(), Some(&file)).unwrap().id.clone()
                };
                s.enter_proposal_review(&id, w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(state(vcx), (Some(0), Some(0), false));
        switch(vcx, 1);
        assert_eq!(state(vcx), (Some(1), Some(1), false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_review_ends_once_the_note_on_disk_no_longer_fits_the_proposal() {
        use crate::watch::{Action, Batch, Change};
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-outdated-{}", std::process::id()));
        let filler: String = (0..60).map(|i| format!("Filler {i}.\n\n")).collect();
        let text = format!("Alpha line.\n\n{filler}Beta line.\n");
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, note) = note_with_proposals(
            &mut cx,
            &dir,
            &text,
            &[&[("Alpha line.", "Alpha revised."), ("Beta line.", "Beta revised.")]],
        );
        vcx.update(|_, cx| {
            let editor = shell.read(cx).editor().unwrap().clone();
            editor.update(cx, |ed, cx| {
                ed.list.scroll_to(ListOffset { item_ix: 20, offset_in_item: px(0.0) });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let id = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let id = s.ai_marks.proposals.read(cx).list()[0].id.clone();
                s.enter_proposal_review(&id, w, cx);
                s.ai_marks.proposals.update(cx, |p, cx| p.stage_one(Verdict::Accept, None, false, cx));
                id
            })
        });
        vcx.run_until_parked();

        // Another program writes the note, and the watcher reports it: whether the review is still
        // open, and the note's text.
        let change = |vcx: &mut gpui::VisualTestContext, text: &str| {
            std::fs::write(&note, text).unwrap();
            let changes = vec![Change { path: note.clone(), action: Action::Modified }];
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.on_disk_batch(Batch { changes, ..Default::default() }, w, cx));
            });
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let s = shell.read(cx);
                (s.ai_marks.proposals.read(cx).active.is_some(), s.editor().unwrap().read(cx).note_text())
            })
        };
        let fits = format!("{text}\nLast line.\n");
        assert_eq!(change(vcx, &fits), (true, fits));
        let changed = text.replace("Beta line.", "Gamma line.");
        assert_eq!(change(vcx, &changed), (false, changed));

        vcx.update(|w, cx| {
            let s = shell.read(cx);
            let editor = s.editor().unwrap();
            let ed = editor.read(cx);
            assert_eq!(ed.list.logical_scroll_top().item_ix, 20, "the note is where it was before the review");
            assert!(s.note_focus_handles(cx)[0].is_focused(w));
            let p = s.ai_marks.proposals.read(cx);
            assert!(p.has_bar_for_tab(editor.entity_id(), Some(&ed.file)));
            assert!(p.note_decision(&id) == Some(Verdict::Accept), "the decision made is kept");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The review's own scrollbar: there when its rows are taller than the
    /// pane, beside the rail of changes, and it moves the review alone.
    #[cfg(feature = "shot")]
    #[test]
    fn a_long_review_has_a_scrollbar_of_its_own() {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, VisualTestContext};
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-scrollbar-{}", std::process::id()));
        let filler: String = (0..120).map(|i| format!("Filler {i}.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("Alpha line.\n\n{filler}Beta line.\n"),
            &[&[("Alpha line.", "Alpha revised."), ("Beta line.", "Beta revised.")]],
        );
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let id = s.ai_marks.proposals.read(cx).list()[0].id.clone();
                s.enter_proposal_review(&id, w, cx);
            });
        });
        vcx.run_until_parked();
        let parts = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let s = shell.read(cx);
                let active = s.ai_marks.proposals.read(cx).active.as_ref().expect("a review");
                (active.list.clone(), active.scrollbar.clone(), s.editor().unwrap().read(cx).list.clone())
            })
        };
        let look = |vcx: &mut VisualTestContext, render, scope| {
            vcx.update(|_, cx| shell.update(cx, |s, cx| s.set_proposal_look(Some(render), Some(scope), cx)));
            vcx.run_until_parked();
        };
        let page = |list: &ListState| {
            let (offset, content, view) = crate::scrollbar::estimated_metrics(list);
            offset / (content - view)
        };
        let (list, bar, note) = parts(vcx);
        let note_top = note.logical_scroll_top();
        let pane = vcx.debug_bounds("proposal-review-pane").expect("the pane is painted");
        // The thumb's middle, and that of the first mark of the rail.
        let places = |vcx: &mut VisualTestContext| {
            let (top, h, _, x) = bar.snapshot().expect("the rows are taller than the pane");
            assert!(x < pane.right() && x > pane.right() - px(crate::scrollbar::HIT_W), "{x:?} in {pane:?}");
            let mark = vcx.debug_bounds("proposal-rail-mark:0").expect("the rail is painted");
            assert!(mark.right() <= pane.right() - px(crate::scrollbar::HIT_W), "{mark:?} lies under the scrollbar");
            (point(x, top + h * 0.5), mark.center())
        };
        // The thumb taken to the middle of the pane, the button still down.
        let hold = |vcx: &mut VisualTestContext| {
            let (grab, _) = places(vcx);
            vcx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
            let to = point(grab.x, pane.center().y);
            vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            let (top, h, _, _) = bar.snapshot().unwrap();
            assert!((top + h * 0.5 - to.y).abs() < px(1.0), "{top:?} + {h:?} / 2 at {to:?}");
            assert!((page(&list) - 0.5).abs() < 0.1, "the page is at {}", page(&list));
            assert!(bar.is_held());
            to
        };
        look(vcx, RenderKind::Rendered, ScopeKind::Full);
        let to = hold(vcx);
        // Another long text lets go of the thumb, and the button is still down.
        look(vcx, RenderKind::Source, ScopeKind::Full);
        assert!(bar.snapshot().is_some() && !bar.is_held());
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        let to = hold(vcx);
        // So do the two changed passages alone, which fit.
        look(vcx, RenderKind::Source, ScopeKind::Changes);
        assert!(!bar.is_held());
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        assert!(bar.snapshot().is_none(), "nothing to scroll");

        // The keys bound to the review, and the wheel over the text, the
        // thumb and the rail, move the same page.
        look(vcx, RenderKind::Rendered, ScopeKind::Full);
        let key = |vcx: &mut VisualTestContext, keys: &str| {
            vcx.simulate_keystrokes(keys);
            vcx.run_until_parked();
            page(&list)
        };
        let wheel = |vcx: &mut VisualTestContext, position| {
            vcx.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Lines(point(0.0, -3.0)),
                ..Default::default()
            });
            vcx.run_until_parked();
            page(&list)
        };
        let end = key(vcx, "end");
        assert!(end > 0.99, "the end is at {end}");
        assert_eq!(key(vcx, "home"), 0.0);
        let one = key(vcx, "pagedown");
        assert!(one > 0.0);
        let two = key(vcx, "down");
        assert!(two > one, "{one} to {two}");
        let mut at = two;
        let (thumb, mark) = places(vcx);
        for position in [pane.center(), thumb, mark] {
            let next = wheel(vcx, position);
            assert!(next > at, "the wheel at {position:?}: {at} to {next}");
            at = next;
        }
        let up = key(vcx, "up");
        assert!(up < at, "{at} to {up}");
        assert!(key(vcx, "pageup") < up);

        // A key while the track is held takes the page over: moving the
        // pointer does not bring it back to the thumb.
        assert_eq!(key(vcx, "home"), 0.0);
        let middle = point(thumb.x, pane.center().y);
        vcx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
        let held = page(&list);
        assert!((held - 0.5).abs() < 0.1 && bar.is_held(), "the page is at {held}");
        let paged = key(vcx, "pagedown");
        assert!(paged > held && !bar.is_held(), "{held} to {paged}");
        // The place, not the fraction: a row measured on the way changes the total.
        let keyed = list.logical_scroll_top();
        vcx.simulate_mouse_move(point(middle.x, middle.y + px(space::S2)), MouseButton::Left, Modifiers::default());
        assert_eq!(list.logical_scroll_top(), keyed, "the page stays where the key took it");
        vcx.simulate_mouse_up(middle, MouseButton::Left, Modifiers::default());
        assert_eq!(list.logical_scroll_top(), keyed);
        assert_eq!(note.logical_scroll_top(), note_top, "the note behind stays where it is");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Puts the proposal `at` of the list under review.
    #[cfg(feature = "shot")]
    fn enter_review(shell: &Entity<Shell>, vcx: &mut gpui::VisualTestContext, at: usize) -> ListState {
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let id = s.ai_marks.proposals.read(cx).list()[at].id.clone();
                s.enter_proposal_review(&id, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.read(cx).ai_marks.proposals.read(cx).active.as_ref().expect("a review").list.clone()
        })
    }

    #[cfg(feature = "shot")]
    fn draw_again(vcx: &mut gpui::VisualTestContext) {
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }

    /// Text on screen is laid out once: neither another frame nor a small scroll lays it out again.
    #[cfg(feature = "shot")]
    #[test]
    fn a_review_lays_out_no_text_it_has_shown() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-layouts-{}", std::process::id()));
        let filler: String = (0..40).map(|i| format!("Filler {i}.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("Alpha line.\n\n{filler}"),
            &[&[("Alpha line.", "Alpha revised.")]],
        );
        crate::textblock::shared_cache::clear();
        crate::trace::reset();
        let list = enter_review(&shell, vcx, 0);
        assert!(crate::trace::miss_counts()[2] > 10, "the rows' text comes from the cache");
        // Every row shown once.
        for keys in ["pagedown", "pagedown", "end", "home"] {
            vcx.simulate_keystrokes(keys);
            vcx.run_until_parked();
        }
        crate::trace::reset();
        draw_again(vcx);
        assert_eq!(crate::trace::miss_counts()[2], 0, "another frame");
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert!(crate::scrollbar::estimated_metrics(&list).0 > px(0.0), "the page has room to move");
        assert_eq!(crate::trace::miss_counts()[2], 0, "a small scroll");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bar looks the proposal up in the note again only when the note's text changed.
    #[cfg(feature = "shot")]
    #[test]
    fn the_bar_looks_the_proposal_up_only_in_a_changed_note() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-bar-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "Alpha line.\n\nBeta line.\n",
            &[&[("Alpha line.", "Alpha revised.")]],
        );
        // Whether the proposal is stale and the note changed, as the bar has it.
        let shown = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let p = shell.read(cx).ai_marks.proposals.read(cx);
                let note = p.bar_note.borrow();
                let note = note.as_ref().expect("the bar is drawn");
                (note.stale.is_some(), note.changed)
            })
        };
        let set_text = |vcx: &mut gpui::VisualTestContext, text: &str| {
            vcx.update(|_, cx| {
                let editor = shell.read(cx).editor().unwrap().clone();
                editor.update(cx, |ed, cx| ed.apply_proposal_text(text.into(), cx));
            });
            draw_again(vcx);
        };
        draw_again(vcx);
        assert_eq!(shown(vcx), (false, false));
        // A lookup would put this right.
        vcx.update(|_, cx| {
            shell.read(cx).ai_marks.proposals.read(cx).bar_note.borrow_mut().as_mut().unwrap().changed = true;
        });
        draw_again(vcx);
        assert_eq!(shown(vcx), (false, true), "nothing changed, nothing is looked up");

        set_text(vcx, "Gamma line.\n\nBeta line.\n");
        assert_eq!(shown(vcx), (true, true));
        set_text(vcx, "Alpha line.\n\nDelta line.\n");
        assert_eq!(shown(vcx), (false, true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bar follows a property and a formula while they are typed, before the note takes them.
    #[cfg(feature = "shot")]
    #[test]
    fn the_bar_follows_what_is_being_typed() {
        use crate::propcard::PropEdit;
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::TextPath;

        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-typing-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "---\nstatus: open\n---\n\nAlpha line.\n\n$$\na\n$$\n",
            &[&[("status: open", "status: done"), ("$$\na\n$$", "$$\nb\n$$")]],
        );
        let editor = vcx.update(|_, cx| shell.read(cx).editor().unwrap().clone());
        // Whether the proposal is stale and the note changed, as the bar has it.
        let bar = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let shell = shell.read(cx);
                let p = shell.ai_marks.proposals.read(cx);
                let tab = shell.editor().unwrap();
                let prop = p.chosen_for_tab(tab.entity_id(), Some(&tab.read(cx).file)).expect("a proposal");
                let (stale, changed) = p.bar_note(tab.entity_id(), prop, tab.read(cx), cx);
                (stale.is_some(), changed)
            })
        };
        assert_eq!(bar(vcx), (false, false));

        vcx.update(|w, cx| {
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, w, cx);
                ed.prop_card.editing =
                    Some(PropEdit::Value { block: 0, key: "status".into(), orig_edit_text: "open".into() });
            });
        });
        for (value, want) in [("shut", (true, true)), ("open", (false, false)), ("late", (true, true))] {
            vcx.update(|w, cx| {
                editor.update(cx, |ed, cx| {
                    ed.prop_value_input.update(cx, |i, cx| i.set_text(value, cx));
                    ed.on_prop_value_input_event(crate::find::FindInputEvent::Changed, w, cx);
                });
            });
            assert_eq!(bar(vcx), want, "status: {value}");
        }
        vcx.update(|_, cx| editor.update(cx, |ed, _| ed.drop_prop_edit()));
        assert_eq!(bar(vcx), (false, false));

        let input = vcx.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                assert!(ed.open_math_display(TextPath::top(2), None, cx));
                ed.math_pop_input().expect("the box is open")
            })
        });
        for (tex, want) in [("c", (true, true)), ("a", (false, false)), ("d", (true, true))] {
            vcx.update(|w, cx| input.update(cx, |i, cx| i.replace_text_in_range(Some(0..1), tex, w, cx)));
            assert_eq!(bar(vcx), want, "{tex}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The three views are as wide as the note's column, full width or not, beside a side panel too.
    #[cfg(feature = "shot")]
    #[test]
    fn every_view_of_a_review_has_the_width_of_the_note() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-width-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "Alpha line.\n\nBeta line.\n",
            &[&[("Alpha line.", "Alpha revised.")]],
        );
        vcx.simulate_resize(size(px(1600.0), px(800.0)));
        enter_review(&shell, vcx, 0);
        let mut panes = Vec::new();
        for (wide, panel) in [(false, false), (false, true), (true, false), (true, true)] {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.wide = wide;
                    s.apply_settings(next, w, cx);
                    s.outline_visible = panel;
                    cx.notify();
                });
            });
            for (render, scope) in [
                (RenderKind::Rendered, ScopeKind::Full),
                (RenderKind::Rendered, ScopeKind::Changes),
                (RenderKind::Source, ScopeKind::Full),
            ] {
                vcx.update(|_, cx| shell.update(cx, |s, cx| s.set_proposal_look(Some(render), Some(scope), cx)));
                draw_again(vcx);
                let pane = vcx.debug_bounds("proposal-review-pane").expect("the pane is painted").size.width;
                let room = pane - px(space::S6 * 2.0);
                let column = vcx.update(|_, cx| {
                    let size = f32::from(shell.read(cx).editor().unwrap().read(cx).style.size);
                    px(crate::settings::current().narrow_column_width_px(size))
                });
                assert!(column < room, "the pane of {pane:?} is wider than the column");
                let row = vcx.debug_bounds("proposal-row:0").expect("the first row is painted").size.width;
                let wanted = if wide { room } else { column };
                assert!(
                    (row - wanted).abs() < px(2.0),
                    "{row:?} for {wanted:?}: full width {wide}, side panel {panel}, {render:?} {scope:?}"
                );
                panes.push(pane);
            }
        }
        assert!(panes[3] < panes[0], "the side panel takes its width from the pane");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Before and after stand side by side in the note's column where the pane is wide enough,
    /// and under each other elsewhere.
    #[test]
    fn the_two_sides_share_the_column() {
        let look = |inner_w: f32| RowLook {
            font_px: 16.0,
            line_height: 1.7,
            list_w: inner_w + 2.0 * space::S6,
            inner_w,
            col_w: inner_w.min(672.0),
            settings_rev: 0,
        };
        let break_w = crate::shell_style::layout::SIDEBAR_BREAK_OVERLAY - space::S6 * 2.0;
        assert!(look(break_w).stacked() && !look(break_w + 1.0).stacked());
        let wide = look(1200.0);
        assert_eq!(wide.side_w(true) + space::S4 * 2.0, wide.col_w);
        assert_eq!(wide.side_w(false) * 2.0 + space::S4 * 4.0, wide.col_w);
    }

    /// A long review knows about how tall its rows are from the start, so that a place far down
    /// is reached and left without a jump.
    #[cfg(feature = "shot")]
    #[test]
    fn a_long_review_has_heights_for_rows_not_yet_shown() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-heights-{}", std::process::id()));
        let filler: String = (0..400).map(|i| format!("Filler {i}.\n\n")).collect();
        let diag = "```mermaid\ngraph TD\nReviewA-->ReviewB\n```";
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("Alpha line.\n\n{filler}{diag}\n"),
            &[&[("Alpha line.", "Alpha revised.")]],
        );
        let list = enter_review(&shell, vcx, 0);
        let rows = list.item_count();
        assert!(list.item_span(rows - 1).is_some(), "every row has a height");
        // The heights are those of the page: a row in the window is as tall as it was taken to be.
        let (hint, line) = vcx.update(|_, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            let cache = p.active.as_ref().unwrap().cache.borrow();
            let cache = cache.as_ref().unwrap();
            (pane::estimate_rows(&cache.body, cache.look)[5], px(cache.look.font_px * cache.look.line_height))
        });
        let shown = list.bounds_for_item(5).expect("the row is laid out").size.height;
        assert!((shown - hint).abs() < line * 0.5, "{shown:?} for {hint:?}");

        let draw_list = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.update(cx, |_, cx| cx.notify()));
            draw_again(vcx);
        };
        // A compile finishing on the resize frame must not clear the
        // newly sized hints or start a second estimation pass.
        let before = list.viewport_bounds().size.width;
        let old_height = list.item_span(rows - 1).unwrap().1;
        let key = crate::diagram::CompileKey::new(diag, crate::theme::current(), 16.0, 500.0);
        pane::ESTIMATES.with(|n| n.set(0));
        crate::diagram_view::seed_compiled_for_test(key, diag, 200.0, 320.0);
        vcx.simulate_resize(size(px(1400.0), px(800.0)));
        draw_list(vcx);
        let width = list.viewport_bounds().size.width;
        assert_ne!(width, before);
        assert_eq!(pane::ESTIMATES.with(|n| n.get()), rows);
        assert!(!list.is_item_measured(rows - 1));
        let new_height = list.item_span(rows - 1).expect("off-screen diagram hint").1;
        assert!(new_height > old_height, "diagram stayed at {old_height:?} or shrank to {new_height:?}");
        vcx.update(|_, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            let active = p.active.as_ref().unwrap();
            assert_eq!(active.last_diagram_compiles.get(), Some(crate::diagram_view::stats().compiles));
            assert_eq!(active.cache.borrow().as_ref().unwrap().look.list_w, f32::from(width));
        });
        let (_, content, view) = crate::scrollbar::estimated_metrics(&list);
        crate::scrollbar::scroll_to_estimated(&list, (content - view) * 0.5);
        draw_list(vcx);
        let middle = list.logical_scroll_top().item_ix;
        assert!(middle.abs_diff(rows / 2) < rows / 10, "row {middle} of {rows} is in the middle");
        list.scroll_by(-line);
        draw_list(vcx);
        let up = list.logical_scroll_top().item_ix;
        assert!(up <= middle && middle - up <= 2, "a line up from row {middle} is row {up}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Of a long list only the part near the window is laid out, and the review opens at the item
    /// that changes.
    #[cfg(feature = "shot")]
    #[test]
    fn a_long_list_under_review_is_laid_out_near_the_window() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-list-{}", std::process::id()));
        let items: String = (0..600).map(|i| format!("- Item {i}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) =
            note_with_proposals(&mut cx, &dir, &items, &[&[("Item 300", "Item changed")]]);
        crate::textblock::shared_cache::clear();
        crate::trace::reset();
        let list = enter_review(&shell, vcx, 0);
        assert_eq!(list.item_count(), 600);
        let laid_out = list.laid_out_item_range();
        assert!(laid_out.contains(&300) && laid_out.len() < 200, "{laid_out:?}");
        let texts = crate::trace::miss_counts()[2];
        assert!(texts > 0 && texts < 400, "{texts} texts laid out");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The rows not yet shown are taken to be as tall as the text size makes them, after it
    /// changes too, so a change far down is reached at once.
    #[cfg(feature = "shot")]
    #[test]
    fn a_far_change_is_in_view_after_the_text_size_changes() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-size-{}", std::process::id()));
        let items: String = (0..600).map(|i| format!("- Item {i}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &items,
            &[&[("Item 2\n", "Item two\n"), ("Item 500", "Item changed")]],
        );
        let list = enter_review(&shell, vcx, 0);
        let hint = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let p = shell.read(cx).ai_marks.proposals.read(cx);
                let cache = p.active.as_ref().unwrap().cache.borrow();
                let cache = cache.as_ref().unwrap();
                pane::estimate_rows(&cache.body, cache.look)[500]
            })
        };
        let small = hint(vcx);
        assert_eq!(list.item_span(500).expect("a height").1, small);
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let mut next = crate::settings::current();
                next.body_size = crate::settings::BODY_SIZE_MAX;
                s.apply_settings(next, w, cx);
            });
        });
        draw_again(vcx);
        let big = hint(vcx);
        assert!(big > small, "{big:?} after {small:?}");
        assert_eq!(list.item_span(500).expect("a height").1, big);

        vcx.update(|_, cx| shell.update(cx, |s, cx| s.go_proposal_change(1, cx)));
        vcx.run_until_parked();
        let row = list.bounds_for_item(500).expect("the row is laid out");
        let view = list.viewport_bounds();
        assert!(
            row.top() >= view.top() && row.bottom() <= view.bottom() + big * 0.5,
            "{row:?} in {view:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A change among the rows on screen leaves the page where it is. One beyond rows that are
    /// taller than taken to be comes to the top of the pane, not under its end.
    #[cfg(feature = "shot")]
    #[test]
    fn a_change_far_down_is_in_view_whatever_the_rows_on_the_way_measure() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-far-{}", std::process::id()));
        let items: String = (0..600).map(|i| format!("- Item {i}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &items,
            &[&[("Item 2\n", "Item two\n"), ("Item 5\n", "Item five\n"), ("Item 500", "Item changed")]],
        );
        let list = enter_review(&shell, vcx, 0);
        let top = list.logical_scroll_top();
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.go_proposal_change(1, cx)));
        vcx.run_until_parked();
        assert_eq!(list.logical_scroll_top(), top, "the next change is on screen");

        vcx.update(|_, cx| {
            list.splice(490..500, 10);
            crate::scrollbar::set_item_height_hints(&list, vec![px(1.0); 600]);
            shell.update(cx, |s, cx| s.go_proposal_change(1, cx));
        });
        vcx.run_until_parked();
        let row = list.bounds_for_item(500).expect("the row is laid out");
        let view = list.viewport_bounds();
        assert!((row.top() - view.top()).abs() < px(1.0), "{row:?} in {view:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An answer adds a line to its card, which the page counts with before it goes on to the next
    /// change.
    #[cfg(feature = "shot")]
    #[test]
    fn an_answer_is_in_the_height_of_its_card_before_the_page_moves() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-answer-{}", std::process::id()));
        let filler: String = (0..60).map(|i| format!("Filler {i}.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("```\nalpha\n```\n\nBeta line.\n\n{filler}"),
            &[&[("alpha", "gamma"), ("Beta line.", "Beta revised.")]],
        );
        let list = enter_review(&shell, vcx, 0);
        let top = list.logical_scroll_top();
        let open = list.item_span(0).expect("a height").1;
        let counted = vcx.update(|_, cx| {
            let proposals = shell.read(cx).ai_marks.proposals.clone();
            proposals.update(cx, |p, cx| {
                p.stage_one(Verdict::Accept, None, false, cx);
                assert_eq!(p.active.as_ref().expect("a review").at, 1);
            });
            list.item_span(0).expect("a height").1
        });
        draw_again(vcx);
        let shown = list.bounds_for_item(0).expect("the card is laid out").size.height;
        assert!(shown > open + px(space::S4), "{shown:?} after {open:?}");
        assert!((shown - counted).abs() < px(2.0), "{shown:?} for {counted:?}");
        assert_eq!(list.logical_scroll_top(), top, "the next change is on screen");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Shows the open review in the other look and draws it.
    #[cfg(feature = "shot")]
    fn show_as(shell: &Entity<Shell>, vcx: &mut gpui::VisualTestContext, render: RenderKind, scope: ScopeKind) {
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.set_proposal_look(Some(render), Some(scope), cx)));
        vcx.run_until_parked();
    }

    /// Accepts the current change, and says what `see` finds before the window is drawn again.
    #[cfg(feature = "shot")]
    fn accept_current<R>(shell: &Entity<Shell>, vcx: &mut gpui::VisualTestContext, see: impl FnOnce() -> R) -> R {
        vcx.update(|_, cx| {
            let proposals = shell.read(cx).ai_marks.proposals.clone();
            proposals.update(cx, |p, cx| {
                p.stage_one(Verdict::Accept, None, false, cx);
                see()
            })
        })
    }

    /// The label of an answer makes the head of a card as tall as itself, which a card that is not
    /// drawn again yet counts with.
    #[cfg(feature = "shot")]
    #[test]
    fn an_answer_is_in_the_height_of_the_head_of_its_card() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-head-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "Alpha line.\n\nBeta line.\n",
            &[&[("Alpha line.", "Alpha revised."), ("Beta line.", "Beta revised.")]],
        );
        let list = enter_review(&shell, vcx, 0);
        show_as(&shell, vcx, RenderKind::Rendered, ScopeKind::Changes);
        let open = list.item_span(0).expect("a height").1;
        let counted = accept_current(&shell, vcx, || list.item_span(0).expect("a height").1);
        draw_again(vcx);
        let shown = list.bounds_for_item(0).expect("the card is laid out").size.height;
        assert!(shown > open, "{shown:?} after {open:?}");
        assert!((shown - counted).abs() < px(1.0), "{shown:?} for {counted:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The label of an answer takes room from the first source line of its change. The next change
    /// stays in view when that line then wraps once more, though it stood at the end of the pane.
    #[cfg(feature = "shot")]
    #[test]
    fn the_next_change_stays_in_view_when_an_answer_wraps_a_source_line() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-wrap-{}", std::process::id()));
        // So many lines that the room the label takes from each comes to more than one.
        let long = ["a"; 1500].join(" ");
        let filler: String = (0..60).map(|i| format!("Filler {i}.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("{long}\n\nBeta line.\n\n{filler}"),
            &[&[(long.as_str(), "Short."), ("Beta line.", "Beta revised.")]],
        );
        let list = enter_review(&shell, vcx, 0);
        show_as(&shell, vcx, RenderKind::Source, ScopeKind::Full);
        let next = vcx.update(|_, cx| {
            let p = shell.read(cx).ai_marks.proposals.read(cx);
            let cache = p.active.as_ref().unwrap().cache.borrow();
            cache.as_ref().unwrap().change_row[1]
        });
        let place = || (list.bounds_for_item(next).expect("the row is laid out"), list.viewport_bounds());
        let tall = px(1600.0);
        vcx.simulate_resize(size(px(1000.0), tall));
        draw_again(vcx);
        let (row, view) = place();
        // The window ends a pixel below the next change.
        vcx.simulate_resize(size(px(1000.0), tall + px(1.0) - (view.bottom() - row.bottom())));
        draw_again(vcx);
        let open = list.item_span(0).expect("a height").1;
        let (row, view) = place();
        assert!(row.bottom() <= view.bottom() && view.bottom() - row.bottom() < px(3.0), "{row:?} in {view:?}");

        let counted = accept_current(&shell, vcx, || list.item_span(0).expect("a height").1);
        assert!(counted > open + px(space::S3), "{counted:?} after {open:?}");
        draw_again(vcx);
        let shown = list.item_span(0).expect("a height").1;
        assert!(shown > open + px(space::S3), "{shown:?} after {open:?}");
        let (row, view) = place();
        assert!(row.top() >= view.top() && row.bottom() <= view.bottom() + px(1.0), "{row:?} in {view:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An answer looks at the height of the row that tells it, before it and after, and at no
    /// other, however long the page is. The rows on screen keep theirs.
    #[cfg(feature = "shot")]
    #[test]
    fn an_answer_estimates_only_its_own_row() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-one-{}", std::process::id()));
        let items: String = (0..400).map(|i| format!("- Item {i}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &items,
            &[&[("Item 2\n", "Item two\n"), ("Item 5\n", "Item five\n")]],
        );
        let list = enter_review(&shell, vcx, 0);
        pane::ESTIMATES.with(|n| n.set(0));
        accept_current(&shell, vcx, || {
            assert_eq!(pane::ESTIMATES.with(|n| n.get()), 2);
            assert!(list.bounds_for_item(2).is_none(), "the answered row is measured again");
            assert!((3..=6).all(|row| list.bounds_for_item(row).is_some()), "the others are not");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A change off the screen comes to the top of the pane, also when every row on the way has
    /// been measured.
    #[cfg(feature = "shot")]
    #[test]
    fn a_change_off_the_screen_comes_to_the_top_over_measured_rows_too() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-seen-{}", std::process::id()));
        let items: String = (0..200).map(|i| format!("- Item {i}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &items,
            &[&[("Item 2\n", "Item two\n"), ("Item 150\n", "Item changed\n")]],
        );
        let list = enter_review(&shell, vcx, 0);
        for item_ix in (0..=150).rev().step_by(10).chain([2]) {
            list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.0) });
            draw_again(vcx);
        }
        assert!((2..=150).all(|row| list.bounds_for_item(row).is_some()), "every row on the way is measured");

        vcx.update(|_, cx| shell.update(cx, |s, cx| s.go_proposal_change(1, cx)));
        vcx.run_until_parked();
        let row = list.bounds_for_item(150).expect("the row is laid out");
        let view = list.viewport_bounds();
        assert!((row.top() - view.top()).abs() < px(1.0), "{row:?} in {view:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An open review reads its texts again once emphasis beside CJK text follows the other rule.
    #[cfg(feature = "shot")]
    #[test]
    fn an_open_review_follows_the_rule_for_cjk_emphasis() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-cjk-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "**定义：**其中\n\nAlpha line.\n",
            &[&[("Alpha line.", "Alpha revised.")]],
        );
        enter_review(&shell, vcx, 0);
        for (on, want) in [(false, "**定义：**其中"), (true, "定义：其中")] {
            let text = marklore_core::read::with_cjk_emphasis(on, || {
                draw_again(vcx);
                vcx.update(|_, cx| {
                    let p = shell.read(cx).ai_marks.proposals.read(cx);
                    let cache = p.active.as_ref().expect("a review").cache.borrow();
                    let CachedBody::Revise { revise, .. } = &cache.as_ref().expect("the pane is drawn").body else {
                        panic!("not the whole text");
                    };
                    revise.doc.flat(&marklore_core::edit::TextPath::top(0)).expect("a paragraph").text
                })
            });
            assert_eq!(text, want, "{on}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A click on an item of a list goes to the change of that item, and an item without one is
    /// not a place to go.
    #[cfg(feature = "shot")]
    #[test]
    fn a_click_on_an_item_goes_to_its_own_change() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-items-{}", std::process::id()));
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            "- one\n- two\n- three\n",
            &[&[("one", "uno"), ("three", "tres")]],
        );
        enter_review(&shell, vcx, 0);
        let click = |vcx: &mut gpui::VisualTestContext, row: &'static str| {
            let at = vcx.debug_bounds(row).expect("the row is painted").center();
            vcx.simulate_click(at, gpui::Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).active.as_ref().expect("a review").at)
        };
        assert_eq!(click(vcx, "proposal-row:2"), 1);
        assert_eq!(click(vcx, "proposal-row:1"), 1);
        assert_eq!(click(vcx, "proposal-row:0"), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A review that is switched, left or withdrawn stops its glide.
    #[cfg(feature = "shot")]
    #[test]
    fn a_review_switched_left_or_withdrawn_stops_its_glide() {
        use gpui::VisualTestContext;
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposal-glide-{}", std::process::id()));
        let filler: String = (0..120).map(|i| format!("Filler {i}.\n\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (shell, vcx, _) = note_with_proposals(
            &mut cx,
            &dir,
            &format!("Alpha line.\n\n{filler}"),
            // Both near the top, where a page down has room to go.
            &[&[("Alpha line.", "Alpha revised.")], &[("Filler 3.", "Filler three.")]],
        );
        vcx.update(|_, cx| cx.set_reduce_motion(false));
        let enter = |vcx: &mut VisualTestContext, at: usize| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let id = s.ai_marks.proposals.read(cx).list()[at].id.clone();
                    s.enter_proposal_review(&id, w, cx);
                });
            });
            vcx.run_until_parked();
        };
        // A page down in the review under way, and the glide it starts.
        let glide = |vcx: &mut VisualTestContext| {
            vcx.simulate_keystrokes("pagedown");
            vcx.run_until_parked();
            let smooth = vcx.update(|_, cx| {
                shell.read(cx).ai_marks.proposals.read(cx).active.as_ref().expect("a review").smooth.clone()
            });
            assert!(smooth.is_animating());
            smooth
        };
        let reviewing = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).ai_marks.proposals.read(cx).active.as_ref().map(|a| a.proposal_id.clone()))
        };

        enter(vcx, 0);
        let first = reviewing(vcx).expect("a review");
        let smooth = glide(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.switch_review_proposal(1, None, w, cx)));
        vcx.run_until_parked();
        assert!(reviewing(vcx).is_some_and(|id| id != first), "the other proposal is under review");
        assert!(!smooth.is_animating(), "switched");

        let smooth = glide(vcx);
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.leave_proposal_review(w, cx)));
        vcx.run_until_parked();
        assert_eq!(reviewing(vcx), None);
        assert!(!smooth.is_animating(), "left");

        enter(vcx, 0);
        let smooth = glide(vcx);
        let gone = reviewing(vcx).expect("a review");
        vcx.update(|_, cx| {
            let props = shell.read(cx).ai_marks.proposals.clone();
            props.update(cx, |p, cx| {
                let rest: Vec<Proposal> = p.list().iter().filter(|p| p.id != gone).cloned().collect();
                p.take(rest, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(reviewing(vcx), None);
        assert!(!smooth.is_animating(), "withdrawn");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A proposed change previews the note it is for; a proposed new note has
    /// no file to show yet.
    #[cfg(feature = "shot")]
    #[test]
    fn menu_rows_preview_the_note_of_an_edit_but_not_a_new_note() {
        use crate::linkpreview::ContentsSurface;
        use crate::shell_style::motion;
        use gpui::{Modifiers, VisualTestContext};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            marklore_core::paths::canonical_temp_dir().join(format!("marklore-proposals-peek-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let lib = dir.0.join("Notes");
        std::fs::create_dir_all(&lib).unwrap();
        let open = lib.join("Open.md");
        let note = lib.join("Note.md");
        std::fs::write(&open, "# Open\n\nOpen text.\n").unwrap();
        std::fs::write(&note, "# Title\n\nAlpha line.\n").unwrap();

        let store = Store::new(dir.0.join("ai"));
        store.write_access(&serde_json::json!({"libraries": [{"path": lib}]})).unwrap();
        // The name a proposal's row is painted under.
        let propose = |proposal: serde_json::Value| -> &'static str {
            let made = store.create_proposal(proposal, now()).unwrap();
            Box::leak(format!("proposal-menu-item:{}", made["id"].as_str().unwrap()).into_boxed_str())
        };
        let edit_row = propose(serde_json::json!({
            "kind": "edit",
            "client": "claude-code",
            "summary": "one edit",
            "file": note,
            "note": "Notes/Note.md",
            "edits": [{"old_text": "Alpha line.", "new_text": "Alpha revised."}],
        }));
        let new_row = propose(serde_json::json!({
            "kind": "note",
            "client": "claude-code",
            "summary": "a new note",
            "file": lib.join("New.md"),
            "note": "Notes/New.md",
            "text": "# New\n",
        }));

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::aimarks::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(open), Default::default(), style, "test-proposals-peek", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.watcher = None;
                s.ai_marks.store = store.clone();
                s.ai_marks.proposals.update(cx, |p, cx| p.set_store(store.clone(), cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposals_menu(w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let hover = |vcx: &mut VisualTestContext, at| {
            vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
            vcx.simulate_mouse_move(at, None, Modifiers { control: true, ..Default::default() });
            vcx.executor().advance_clock(motion::LINK_PREVIEW_CTRL);
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        // Whether a card is open, and whether the menu is.
        let state = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let s = shell.read(cx);
                (s.note_peek().read(cx).is_visible(), s.ai_marks.proposals.read(cx).is_menu_open())
            })
        };
        let on_edit = vcx.debug_bounds(edit_row).expect("the row of the edit").center();
        let on_new = vcx.debug_bounds(new_row).expect("the row of the new note").center();
        let menu_b = vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.is_peek_blocked(cx));
            assert!(!s.allows_contents_peek(ContentsSurface::Page, on_edit, cx));
            assert!(s.allows_contents_peek(ContentsSurface::AiMarks, on_edit, cx));
            s.ai_marks.proposals.read(cx).menu_bounds.get().expect("the menu was painted")
        });

        hover(vcx, on_new);
        assert_eq!(state(vcx), (false, true));

        // A user-created file at the new-note proposal's target path must not be previewed.
        std::fs::write(lib.join("New.md"), "# User file\n\nExisting text.\n").unwrap();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.ai_marks.proposals.update(cx, |p, cx| p.refresh(cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let on_new = vcx.debug_bounds(new_row).expect("the row of the new note").center();
        hover(vcx, on_new);
        assert_eq!(state(vcx), (false, true));

        hover(vcx, on_edit);
        assert_eq!(state(vcx), (true, true));
        let card_b = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            assert!(pk.is_surface_active(ContentsSurface::AiMarks));
            assert_eq!(pk.active_path(), Some(note.as_path()));
            pk.card_bounds().expect("the card was painted")
        });
        assert!(card_b.right() <= menu_b.left() || card_b.left() >= menu_b.right());

        // Escape closes the card first and keeps the menu.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert_eq!(state(vcx), (false, true));

        // Closing the menu closes the card opened from it.
        hover(vcx, on_edit);
        assert_eq!(state(vcx), (true, true));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.toggle_proposals_menu(w, cx)));
        vcx.run_until_parked();
        assert_eq!(state(vcx), (false, false));
    }
}
