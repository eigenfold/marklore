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
    AnyElement, App, Bounds, Context, Entity, EntityId, FocusHandle, HighlightStyle,
    ListAlignment, ListOffset, ListState, MouseButton, Pixels, Point, ScrollHandle, SharedString,
    Size, Stateful, StyledText, Task, WeakEntity, Window, canvas, div, list, point, px, size,
};
use marklore_ai::edits::{self, EditError, Revision};
use marklore_ai::review::{self, Decision, Feedback, Verdict};
use marklore_ai::store::{Store, now};
use marklore_core::edit::TextPath;
use marklore_core::i18n::{Lang, lang, t, tf};

use super::keys::{
    self, BarBtnTone, ReviewFocus, ReviewScrollDir, action_shell, bar_btn, bar_btn_styled,
    bar_color_for, bar_icon_btn, click_shell, key_shell, more_btn, note_pill, seg_btn,
    state_pill, with_shot_probe,
};
use super::{
    ProposalAcceptOne, ProposalActivate, ProposalExit, ProposalNext, ProposalPrev,
    ProposalRejectOne, ProposalScrollBottom, ProposalScrollDown, ProposalScrollPageDown,
    ProposalScrollPageUp, ProposalScrollTop, ProposalScrollUp, ProposalShiftTab, ProposalTab,
    ProposalsMenuClose, ProposalsMenuConfirm, ProposalsMenuDown, ProposalsMenuEnd,
    ProposalsMenuHome, ProposalsMenuPageDown, ProposalsMenuPageUp, ProposalsMenuUp,
    RejectMenuClose, RejectMenuConfirm, RejectMenuDown, RejectMenuUp,
};
use super::proposals::{
    self, ChangeState, Proposal, ProposalKind, RenderKind, ReviewState, ScopeKind,
};
use super::review_doc::{
    self, ChangeKind, CompareDoc, ReviseDoc, ReviseRow, ReviewColors, SourceDoc, SourceItem,
    SourceRow,
};
use crate::ctxmenu::{ListEdge, ListStep, MenuRow, step_list_cursor};
use crate::editor::Editor;
use crate::floating::{Align, FloatSpec, Side, mount_in_window, place_floating, record_bounds, record_scroll_bounds};
use crate::history::NavAnchor;
use crate::icons::{self, Icon};
use crate::linkpreview::{
    PreviewRenderCtx, render_preview_block_with, render_preview_footnotes_section_standalone,
};
use crate::scrollbar::OVERDRAW;
use crate::sections::{self, Place};
use crate::shell::Shell;
use crate::shell_style::{
    ChromeInsets, elevation, layout, mono_font, radius, space, tabular_nums, typography, ui_font,
};
use crate::theme::{self, ProposalPalette};
use crate::tooltip::Tooltip;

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
const BADGE_SIZE: f32 = 16.0;
const SUMMARY_MIN_W: f32 = 120.0;
const COUNT_MIN_W: f32 = 64.0;
const PROGRESS_MIN_W: f32 = 76.0;
const COMPARE_MAX_W: f32 = 920.0;
const SOURCE_MAX_W: f32 = 920.0;
const LINE_NO_W: f32 = 40.0;
const SIGN_W: f32 = 16.0;
const SOURCE_FONT_SIZE: f32 = typography::CHROME_SM.size;
const SOURCE_LINE_H: f32 = typography::CHROME_MD.line_height;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    theme_dark: bool,
    lang: Lang,
    render: RenderKind,
    scope: ScopeKind,
    state_rev: u64,
    font_bits: u32,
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

struct CachedView {
    key: CacheKey,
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
    rail_height: Rc<Cell<f32>>,
    last_diagram_compiles: Cell<u64>,
    cache: RefCell<Option<CachedView>>,
}

impl ActiveReview {
    pub fn items(&self) -> &[usize] {
        if self.kind == ProposalKind::Note {
            &[0]
        } else {
            &self.indexes
        }
    }

    fn sync_cache(&self, state: &ReviewState, font_size: f32) {
        let pp = theme::proposal_palette();
        let key = CacheKey {
            theme_dark: theme::current().is_dark(),
            lang: lang(),
            render: self.render,
            scope: self.scope,
            state_rev: state.revision,
            font_bits: font_size.to_bits(),
        };
        let mut guard = self.cache.borrow_mut();
        if guard.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        let states = state.states_for(&self.proposal_id, self.items());
        let colors = review_colors(pp);
        let is_note = self.kind == ProposalKind::Note;
        let (body, row_count, change_row, change_kinds) = match self.render {
            RenderKind::Rendered if is_note || self.scope == ScopeKind::Full => {
                let revise = review_doc::build_revise_doc(
                    &self.before_unix,
                    &self.after_unix,
                    &self.revs,
                    &states,
                    &colors,
                );
                let block_refs: Vec<_> = revise.doc.blocks.iter().map(|e| &e.block).collect();
                let places = sections::places(&block_refs, font_size);
                let last_visible = (0..revise.doc.blocks.len())
                    .rev()
                    .find(|&b| !revise.footnotes.is_def_block(b));
                let row_count = revise.rows.len();
                let change_row = revise.change_row.clone();
                let change_kinds = revise.change_kinds.clone();
                (
                    CachedBody::Revise {
                        revise,
                        places,
                        last_visible,
                    },
                    row_count,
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
                let row_count = cmp.cards.len();
                let change_row = (0..row_count).collect();
                let change_kinds = cmp.cards.iter().map(|c| c.kind).collect();
                (CachedBody::Compare(cmp), row_count, change_row, change_kinds)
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
                let row_count = src.items.len();
                let change_row = src.change_item.clone();
                let change_kinds = src.change_kinds.clone();
                (CachedBody::Source(src), row_count, change_row, change_kinds)
            }
        };
        let reset_list = guard
            .as_ref()
            .is_none_or(|old| old.row_count != row_count || old.key.render != key.render || old.key.scope != key.scope);
        if reset_list {
            self.list.reset(row_count);
        }
        *guard = Some(CachedView {
            key,
            body,
            row_count,
            change_row,
            change_kinds,
        });
    }

    fn reveal_current(&self) {
        if let Some(cache) = self.cache.borrow().as_ref()
            && let Some(&row) = cache.change_row.get(self.at)
            && row < cache.row_count
        {
            self.list.scroll_to_reveal_item(row);
        }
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

    pub(crate) fn scroll_review(&mut self, dir: ReviewScrollDir, cx: &mut Context<Self>) {
        let Some(active) = &self.active else { return };
        let view_h = active.rail_height.get().max(160.0);
        let page = (view_h * 0.85).max(160.0);
        let line = space::S6 * 2.0;
        match dir {
            ReviewScrollDir::Up => active.list.scroll_by(px(-line)),
            ReviewScrollDir::Down => active.list.scroll_by(px(line)),
            ReviewScrollDir::PageUp => active.list.scroll_by(px(-page)),
            ReviewScrollDir::PageDown => active.list.scroll_by(px(page)),
            ReviewScrollDir::Top => active.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.0) }),
            ReviewScrollDir::Bottom => {
                let last = active.list.item_count().saturating_sub(1);
                active.list.scroll_to_reveal_item(last);
                active.list.scroll_by(px(view_h * 2.0));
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
                Block::Raw { kind: RawKind::Code, source } if crate::diagram::may_be_mermaid(source) => "mermaid",
                Block::Raw { kind: RawKind::Code, .. } => "code",
                Block::Raw { kind: RawKind::Table, .. } => "table",
                Block::Raw { kind: RawKind::Quote, .. } => "quote",
                Block::Raw { kind: RawKind::Html, source } if marklore_core::imglayout::is_html_image_line(source) => "image",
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
                    .map(|r| match r {
                        ReviseRow::Block { block_ix, kind, note, .. } => {
                            let bk = revise.doc.blocks.get(*block_ix).map(|e| block_kind(&e.block));
                            let texts: Vec<String> = revise
                                .doc
                                .places_in(*block_ix)
                                .into_iter()
                                .filter_map(|p| revise.doc.flat(&p).map(|f| f.text))
                                .collect();
                            serde_json::json!({
                                "kind": "block",
                                "changed": kind.is_some(),
                                "note": note,
                                "block_kinds": bk.into_iter().collect::<Vec<_>>(),
                                "texts": texts,
                            })
                        }
                        ReviseRow::ChangedBlock { before_doc, after_doc, unfold_details, note, .. } => {
                            let (bk, bt) = doc_dump(before_doc);
                            let (ak, at) = doc_dump(after_doc);
                            serde_json::json!({
                                "kind": "changed_block",
                                "note": note,
                                "unfold_details": unfold_details,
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
                            "unfold_details": c.unfold_details,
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
        let input = cx.new(|cx| {
            crate::settings_ui::TemplateInput::for_proposal_reason(
                shell,
                initial,
                t("说明原因（选填）"),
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
        let text = popup.input.read(cx).buf.text.trim().to_owned();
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
        font_size: f32,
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
            let revs = edits::revisions(&located.unix_text, &located.changes);
            (located.unix_text, located.after_unix, revs, located.indexes)
        };
        let max_at = if prop.kind == ProposalKind::Note {
            0
        } else {
            indexes.len().saturating_sub(1)
        };
        let at = prev.map_or(0, |a| a.at.min(max_at));
        let focus = prev.map_or_else(|| cx.focus_handle(), |a| a.focus.clone());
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
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            rail_height: Rc::new(Cell::new(0.0)),
            last_diagram_compiles: Cell::new(crate::diagram_view::stats().compiles),
            cache: RefCell::new(None),
        };
        active.sync_cache(&self.state, font_size);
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
        let gone = self.active.take()?;
        cx.notify();
        Some((gone.tab_id, gone.saved_anchor))
    }

    pub(crate) fn set_look(
        &mut self,
        render: Option<RenderKind>,
        scope: Option<ScopeKind>,
        font_size: f32,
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
        active.sync_cache(&self.state, font_size);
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
                    review::decide(&store, &id_bg, Decision::Failed(&msg), Feedback::default(), None)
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
                    .min_w(px(BADGE_SIZE))
                    .h(px(BADGE_SIZE))
                    .rounded(px(radius::PILL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(p.accent)
                    .text_color(p.paper)
                    .text_size(px(typography::CHROME_XS.size))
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

    #[allow(clippy::too_many_arguments)]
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
        let md = typography::CHROME_MD;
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
                                bar_btn_styled("proposal-reason-cancel", t("取消"), BarBtnTone::Secondary, layout::CONTROL_H, false, false)
                                    .on_click(click_shell(&weak, |s, window, cx| s.cancel_proposal_reason(window, cx))),
                            )
                            .child(
                                bar_btn_styled("proposal-reason-submit", t("确定"), BarBtnTone::Primary, layout::CONTROL_H, false, false)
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
        let (xs, sm, md) = (typography::CHROME_XS, typography::CHROME_SM, typography::CHROME_MD);
        let weak = self.shell.clone();
        let mut rows = Vec::with_capacity(self.list.len());
        for (ix, prop) in self.list.iter().enumerate() {
            let pid = prop.id.clone();
            let sub = tf!("{}：{}", prop.author(), prop.summary);
            let focused = ix == self.menu_index;
            let key = format!("proposal-menu-item:{pid}");
            let (peek, peek_open) = (prop.kind == ProposalKind::Edit && !self.missing.contains(&prop.file))
                .then(|| shell.marks_note_peek(&key, &prop.file, &self.menu_bounds, cx))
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
                    .on_click(click_shell(&weak, move |s, window, cx| s.open_proposal_by_id(&pid, window, cx)))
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
                    .on_action(action_shell::<ProposalsMenuConfirm>(&weak, |s, w, cx| s.confirm_proposals_menu(w, cx)))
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

    pub(crate) fn render_bar(
        &self,
        tab_id: EntityId,
        note_path: Option<&Path>,
        note_text: &str,
        dirty: bool,
        insets: ChromeInsets,
        cx: &App,
    ) -> Option<AnyElement> {
        let mine = self.for_tab(tab_id, note_path);
        let prop = self.chosen_for_tab(tab_id, note_path)?;
        let p = theme::palette();
        let pp = theme::proposal_palette();
        let sm = typography::CHROME_SM;
        let md = typography::CHROME_MD;
        let weak = self.shell.clone();
        let left_clear = insets.left_toggle_clear.max(insets.left_overlay_w + space::S3).max(space::S3);
        let right_clear = insets.right_toggle_clear.max(insets.right_overlay_w + space::S3).max(space::S3);

        let located = if prop.kind == ProposalKind::Edit {
            Some(proposals::locate_proposal(note_text, prop))
        } else {
            None
        };
        let stale_err = located.as_ref().and_then(|r| r.as_ref().err().cloned());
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
                bar_btn_styled("proposal-dismiss-stale", t("关闭提议"), BarBtnTone::DangerSecondary, layout::ROW_H, self.busy, false)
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
            .min_h(px(layout::TOPBAR_H))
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
                layout::ROW_H,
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
                layout::ROW_H,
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
                        layout::ROW_H,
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
                        layout::ROW_H,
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
            active.list.remeasure();
        }
    }

    pub(crate) fn render_review_pane(
        &self,
        proposals_entity: &Entity<Proposals>,
        ed_entity: &Entity<Editor>,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let ed = ed_entity.read(cx);
        let active = self.active.as_ref().filter(|a| a.tab_id == ed_entity.entity_id())?;
        let font_size = f32::from(ed.style.size);
        active.sync_cache(&self.state, font_size);
        let compiles = crate::diagram_view::stats().compiles;
        if compiles != active.last_diagram_compiles.get() {
            active.last_diagram_compiles.set(compiles);
            active.list.remeasure();
        }

        let p = theme::palette();
        let weak = self.shell.clone();
        let weak_list = weak.clone();
        let prop_entity = proposals_entity.clone();
        let ed_weak = ed_entity.downgrade();
        let ed_ent = ed_entity.clone();
        let list_state = active.list.clone();
        let focus = active.focus.clone();
        let rail_height = active.rail_height.clone();

        let (total_rows, change_row, change_kinds) = {
            let guard = active.cache.borrow();
            let cache = guard.as_ref()?;
            (cache.row_count, cache.change_row.clone(), cache.change_kinds.clone())
        };
        let states = self.state.states_for(&active.proposal_id, active.items());
        let shown_at = active.at;
        let is_note = active.kind == ProposalKind::Note;
        let vp_w = f32::from(window.viewport_size().width);

        let list_state_smooth = list_state.clone();
        let body_list = list(list_state, move |ix, window, cx| {
            let prop_read = prop_entity.read(cx);
            let Some(active) = prop_read.active.as_ref() else {
                return div().into_any_element();
            };
            let guard = active.cache.borrow();
            let Some(cache) = guard.as_ref() else {
                return div().into_any_element();
            };
            let ed = ed_ent.read(cx);
            let style = &ed.style;
            let col_w = px(crate::settings::current().column_width_px(f32::from(style.size)));
            let is_first = ix == 0;
            let is_last = ix + 1 == cache.row_count;
            let mut row = match &cache.body {
                CachedBody::Revise { revise, places, last_visible } => render_revise_row(
                    ix,
                    revise,
                    places,
                    *last_visible,
                    active.at,
                    vp_w,
                    col_w,
                    &active.note_path,
                    style,
                    ed,
                    &ed_weak,
                    &weak_list,
                    window,
                    cx,
                ),
                CachedBody::Compare(cmp) => render_compare_row(
                    ix,
                    cmp,
                    active.at,
                    vp_w,
                    &active.note_path,
                    style,
                    ed,
                    &ed_weak,
                    &weak_list,
                    window,
                    cx,
                ),
                CachedBody::Source(src) => render_source_row(
                    ix,
                    src,
                    is_first,
                    is_last,
                    active.at,
                    &weak_list,
                    cx,
                ),
            };
            if is_first {
                row = div().w_full().pt(px(space::S5)).child(row).into_any_element();
            }
            if is_last {
                row = div().w_full().pb(px(space::S6)).child(row).into_any_element();
            }
            row
        })
        .size_full();

        let rail = (!is_note && !change_row.is_empty()).then(|| {
            render_change_rail(
                total_rows,
                &change_row,
                &change_kinds,
                &states,
                shown_at,
                rail_height.clone(),
                &weak,
            )
        });

        let prop_click = proposals_entity.clone();
        Some(
            div()
                .id("proposal-review-pane")
                .key_context("ProposalReview")
                .track_focus(&focus)
                .relative()
                .size_full()
                .bg(p.reading_paper)
                .on_action(action_shell::<ProposalScrollUp>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Up, cx);
                }))
                .on_action(action_shell::<ProposalScrollDown>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Down, cx);
                }))
                .on_action(action_shell::<ProposalScrollPageUp>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::PageUp, cx);
                }))
                .on_action(action_shell::<ProposalScrollPageDown>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::PageDown, cx);
                }))
                .on_action(action_shell::<ProposalScrollTop>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Top, cx);
                }))
                .on_action(action_shell::<ProposalScrollBottom>(&weak, |s, _, cx| {
                    s.scroll_proposal_review(ReviewScrollDir::Bottom, cx);
                }))
                .on_action(action_shell::<ProposalTab>(&weak, |s, _, cx| {
                    s.tab_proposal_review(false, cx);
                }))
                .on_action(action_shell::<ProposalShiftTab>(&weak, |s, _, cx| {
                    s.tab_proposal_review(true, cx);
                }))
                .on_action(action_shell::<ProposalActivate>(&weak, |s, window, cx| {
                    s.activate_proposal_review_focus(window, cx);
                }))
                .on_action(action_shell::<ProposalNext>(&weak, |s, _, cx| {
                    s.go_proposal_change(1, cx);
                }))
                .on_action(action_shell::<ProposalPrev>(&weak, |s, _, cx| {
                    s.go_proposal_change(-1, cx);
                }))
                .on_action(action_shell::<ProposalAcceptOne>(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Accept, None, false, window, cx);
                }))
                .on_action(action_shell::<ProposalRejectOne>(&weak, |s, window, cx| {
                    s.decide_proposal_one(Verdict::Reject, None, false, window, cx);
                }))
                .on_action(action_shell::<ProposalExit>(&weak, |s, window, cx| {
                    s.escape_proposal_review(window, cx);
                }))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    prop_click.update(cx, |p, cx| p.clear_bar_focus(cx));
                    window.focus(&focus, cx);
                })
                .child(
                    canvas(
                        move |bounds, _, _| {
                            rail_height.set(f32::from(bounds.size.height));
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    div()
                        .relative()
                        .size_full()
                        .px(px(space::S6))
                        .child(body_list)
                        .child(crate::smooth_scroll::wheel_for_list(
                            "proposal-review-smooth",
                            list_state_smooth,
                            None,
                        )),
                )
                .children(rail)
                .into_any_element(),
        )
    }
}

fn collect_details_in(block: &marklore_core::Block, path: &TextPath, out: &mut HashMap<TextPath, bool>) {
    use marklore_core::Block;
    use marklore_core::edit::Step;
    match block {
        Block::Details { children, .. } => {
            out.insert(path.clone(), false);
            for (ci, child) in children.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Details(ci));
                collect_details_in(child, &cp, out);
            }
        }
        Block::Quote(children) => {
            for (ci, child) in children.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Quote(ci));
                collect_details_in(child, &cp, out);
            }
        }
        Block::List { items, .. } => {
            for (ii, item) in items.iter().enumerate() {
                for (ci, child) in item.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::List(ii, ci));
                    collect_details_in(child, &cp, out);
                }
            }
        }
        Block::Columns(cols) => {
            for (col_ix, col) in cols.iter().enumerate() {
                for (ci, child) in col.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Column(col_ix, ci));
                    collect_details_in(child, &cp, out);
                }
            }
        }
        _ => {}
    }
}

fn unfold_details_map(doc: &marklore_core::Document) -> HashMap<TextPath, bool> {
    let mut map = HashMap::new();
    for (b, entry) in doc.blocks.iter().enumerate() {
        collect_details_in(&entry.block, &TextPath::top(b), &mut map);
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn render_before_after_sides(
    id_tag: &'static str,
    ix: usize,
    before_doc: &marklore_core::Document,
    after_doc: &marklore_core::Document,
    unfold_details: bool,
    stacked: bool,
    side_w: Pixels,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    rejected: bool,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let xs = typography::CHROME_XS;
    let ui = ui_font(cx);
    let side_style = {
        let mut s = style.clone();
        s.size = style.size * 0.94;
        s
    };

    let render_side = |side_name: &'static str,
                       label: &'static str,
                       title_color: gpui::Hsla,
                       doc: &marklore_core::Document,
                       window: &mut Window| {
        let folds = if unfold_details {
            unfold_details_map(doc)
        } else {
            HashMap::new()
        };
        let mut col = div()
            .id(SharedString::from(format!("{id_tag}:{ix}:{side_name}")))
            .flex_1()
            .min_w_0()
            .px(px(space::S4))
            .py(px(space::S3))
            .flex()
            .flex_col()
            .gap(px(space::S2))
            .child(
                div()
                    .font(ui.clone())
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(title_color)
                    .child(label),
            );
        if doc.blocks.is_empty() {
            let sm = typography::CHROME_SM;
            col = col.child(
                div()
                    .font(ui.clone())
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.muted)
                    .child(t("（无）")),
            );
        } else {
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: 0,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let ctx = PreviewRenderCtx {
                doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: None,
                details_folds: &folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: 0.0,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            for (b_ix, entry) in doc.blocks.iter().enumerate() {
                col = col.child(render_preview_block_with(
                    &entry.block,
                    &TextPath::top(b_ix),
                    side_w,
                    &side_style,
                    &ctx,
                    window,
                ));
            }
        }
        col
    };

    let before_col = render_side("before", t("原文"), pp.del_bar, before_doc, window);
    let after_col = render_side("after", t("修改后"), pp.add_bar, after_doc, window)
        .when(!stacked, |d| d.border_l_1().border_color(p.line))
        .when(stacked, |d| d.border_t_1().border_color(p.line));

    let mut sides = div()
        .w_full()
        .flex()
        .when(!stacked, |d| d.flex_row())
        .when(stacked, |d| d.flex_col())
        .child(before_col)
        .child(after_col);
    if rejected {
        sides = sides.opacity(0.55);
    }
    sides.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_revise_row(
    ix: usize,
    revise: &ReviseDoc,
    places: &[Place],
    last_visible: Option<usize>,
    shown_at: usize,
    vp_w: f32,
    col_w: Pixels,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    weak: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let empty_folds = HashMap::new();
    let Some(row) = revise.rows.get(ix) else {
        return div().into_any_element();
    };
    match row {
        ReviseRow::DeletedBlock {
            doc,
            change_ix,
            rejected,
            badge,
        } => {
            let is_cur = *change_ix == shown_at;
            let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
            let bar_col = bar_color_for(ChangeKind::Del, *rejected, pp, p);
            let ch = *change_ix;
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let inner_w = (col_w - px(space::S4)).max(px(120.0));
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: 0,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let ctx = PreviewRenderCtx {
                doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: None,
                details_folds: &empty_folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: 0.0,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            let mut body_col = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(space::S2));
            for (b_ix, entry) in doc.blocks.iter().enumerate() {
                body_col = body_col.child(render_preview_block_with(
                    &entry.block,
                    &TextPath::top(b_ix),
                    inner_w,
                    style,
                    &ctx,
                    window,
                ));
            }
            let mut inner = div()
                .id(SharedString::from(format!("proposal-del-row:{ix}")))
                .w_full()
                .relative()
                .my(px(space::S1))
                .px(px(space::S3))
                .py(px(space::S2))
                .rounded(px(radius::SM))
                .bg(if *rejected { pp.del_rejected_bg } else { pp.del_bg })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
                .child(
                    div()
                        .absolute()
                        .left(px(-space::S3))
                        .top(px(space::INSET_HAIR))
                        .bottom(px(space::INSET_HAIR))
                        .w(px(bar_w))
                        .bg(bar_col),
                )
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(space::S2))
                        .child(body_col)
                        .children(pill),
                );
            if *rejected {
                inner = inner.opacity(0.85);
            }
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(inner))
                .into_any_element()
        }
        ReviseRow::ChangedBlock {
            before_doc,
            after_doc,
            unfold_details,
            prefer_stack,
            kind,
            changes,
            state,
            badge,
            note,
        } => {
            let is_cur = changes.contains(&shown_at);
            let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
            let rejected = *state == Some(ChangeState::Rejected);
            let bar_col = bar_color_for(*kind, rejected, pp, p);
            let target = changes.first().copied().unwrap_or(0);
            let stacked = *prefer_stack || vp_w <= layout::SIDEBAR_BREAK_OVERLAY;
            let avail_w = (px(vp_w) - px(space::S6 * 2.0)).min(col_w);
            let side_w = if stacked {
                (avail_w - px(space::S4 * 2.0)).max(px(120.0))
            } else {
                ((avail_w - px(space::S4 * 4.0)) * 0.5).max(px(120.0))
            };
            let sides = render_before_after_sides(
                "revise-side",
                ix,
                before_doc,
                after_doc,
                *unfold_details,
                stacked,
                side_w,
                note_path,
                style,
                ed,
                ed_weak,
                rejected,
                window,
                cx,
            );
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let note_badge = note.as_deref().map(|n| note_pill(n, cx));
            let sm = typography::CHROME_SM;
            let card = div()
                .id(SharedString::from(format!("proposal-changed-block:{ix}")))
                .w_full()
                .relative()
                .my(px(space::S2))
                .rounded(px(radius::MD))
                .border_1()
                .border_color(if is_cur { p.accent } else { p.line })
                .bg(p.paper)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(target, cx)))
                .when(note_badge.is_some() || pill.is_some(), |d| {
                    d.child(
                        div()
                            .w_full()
                            .px(px(space::S3))
                            .py(px(space::S2))
                            .bg(p.panel)
                            .border_b_1()
                            .border_color(p.line)
                            .flex()
                            .items_center()
                            .gap(px(space::S2))
                            .font(ui_font(cx))
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .children(note_badge)
                            .children(pill),
                    )
                })
                .child(sides);
            let box_el = div()
                .w_full()
                .relative()
                .child(card)
                .child(
                    div()
                        .absolute()
                        .left(px(-space::S3))
                        .top(px(space::S2))
                        .bottom(px(space::S2))
                        .w(px(bar_w))
                        .bg(bar_col),
                );
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(col_w).child(box_el))
                .into_any_element()
        }
        ReviseRow::Block {
            block_ix,
            kind,
            changes,
            state,
            badge,
            note,
        } => {
            let Some(entry) = revise.doc.blocks.get(*block_ix) else {
                return div().into_any_element();
            };
            let place = places.get(*block_ix).copied().unwrap_or_default();
            if place.anchor && kind.is_none() {
                return div().h(px(0.0)).into_any_element();
            }
            let img_ctx = crate::images::ImageContext {
                store: ed.images.clone(),
                note_path: note_path.to_path_buf(),
                library_root: ed.library_root.clone(),
                block_ix: *block_ix,
                viewport_h: 0.0,
                hits: None,
                layout: None,
            };
            let render_ctx = PreviewRenderCtx {
                doc: &revise.doc,
                formulas: &ed.formulas,
                note_path,
                ed_weak,
                images: Some(&img_ctx),
                footnotes: (!revise.footnotes.is_empty()).then_some(&revise.footnotes),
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
                &entry.block,
                &TextPath::top(*block_ix),
                col_w,
                style,
                &render_ctx,
                window,
            );
            let pill = badge.and_then(|(_, st)| state_pill(st, cx));
            let note_badge = note.as_deref().map(|n| note_pill(n, cx));
            let content = if pill.is_some() || note_badge.is_some() {
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(space::S2))
                    .child(div().flex_1().min_w_0().child(block_el))
                    .children(note_badge)
                    .children(pill)
                    .into_any_element()
            } else {
                block_el
            };

            let mut box_el = div()
                .id(SharedString::from(format!("proposal-revise-block:{ix}")))
                .w_full()
                .relative()
                .pt(px(place.space_above))
                .pl(px(place.indent))
                .child(content);

            if let Some(kind) = kind {
                let is_cur = changes.contains(&shown_at);
                let bar_w = if is_cur { space::S1 } else { space::INSET_HAIR };
                let rejected = *state == Some(ChangeState::Rejected);
                let bar_col = bar_color_for(*kind, rejected, pp, p);
                let target = changes.first().copied().unwrap_or(0);
                box_el = box_el
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(target, cx)))
                    .child(
                        div()
                            .absolute()
                            .left(px(-space::S3))
                            .top(px(place.space_above + space::INSET_HAIR))
                            .bottom(px(space::INSET_HAIR))
                            .w(px(bar_w))
                            .bg(bar_col),
                    );
            }

            let show_fn = last_visible == Some(*block_ix) && !revise.footnotes.is_empty();
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(col_w)
                        .flex()
                        .flex_col()
                        .child(box_el)
                        .when(show_fn, |d| {
                            d.child(render_preview_footnotes_section_standalone(
                                &revise.doc,
                                col_w,
                                style,
                                &ed.formulas,
                                note_path,
                                ed_weak,
                                &revise.footnotes,
                                window,
                            ))
                        }),
                )
                .into_any_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_compare_row(
    ix: usize,
    cmp: &CompareDoc,
    shown_at: usize,
    vp_w: f32,
    note_path: &Path,
    style: &crate::textblock::TextStyle,
    ed: &Editor,
    ed_weak: &WeakEntity<Editor>,
    weak: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let Some(card) = cmp.cards.get(ix) else {
        return div().into_any_element();
    };
    let p = theme::palette();
    let sm = typography::CHROME_SM;
    let ui = ui_font(cx);
    let is_cur = card.change_ix == shown_at;
    let stacked = vp_w <= layout::SIDEBAR_BREAK_OVERLAY;
    let col_w = px(crate::settings::current().column_width_px(f32::from(style.size)));
    let avail_w = (px(vp_w) - px(space::S6 * 2.0)).min(px(COMPARE_MAX_W));
    let side_w = if stacked {
        (avail_w - px(space::S4 * 2.0)).min(col_w).max(px(120.0))
    } else {
        ((avail_w - px(space::S4 * 4.0)) * 0.5).min(col_w).max(px(120.0))
    };
    let sides = render_before_after_sides(
        "compare-side",
        ix,
        &card.before_doc,
        &card.after_doc,
        card.unfold_details,
        stacked,
        side_w,
        note_path,
        style,
        ed,
        ed_weak,
        card.state == ChangeState::Rejected,
        window,
        cx,
    );
    let note_badge = card.note.as_deref().map(|n| note_pill(n, cx));

    let ch = card.change_ix;
    let card_el = div()
        .id(SharedString::from(format!("proposal-compare-card:{ch}")))
        .w_full()
        .max_w(px(COMPARE_MAX_W))
        .mb(px(space::S3))
        .rounded(px(radius::MD))
        .border_1()
        .border_color(if is_cur { p.accent } else { p.line })
        .bg(p.paper)
        .overflow_hidden()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
        .child(
            div()
                .w_full()
                .px(px(space::S3))
                .py(px(space::S2))
                .bg(p.panel)
                .border_b_1()
                .border_color(p.line)
                .flex()
                .items_center()
                .gap(px(space::S2))
                .font(ui)
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.muted)
                .font_features(tabular_nums())
                .child(tf!("第 {} 处", ch + 1))
                .children(note_badge)
                .children(state_pill(card.state, cx)),
        )
        .child(sides);

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(card_el)
        .into_any_element()
}

fn render_source_row(
    ix: usize,
    src: &SourceDoc,
    is_first: bool,
    is_last: bool,
    shown_at: usize,
    weak: &WeakEntity<Shell>,
    cx: &App,
) -> AnyElement {
    let Some(item) = src.items.get(ix) else {
        return div().into_any_element();
    };
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let mono = mono_font(cx);

    let paint_row = |row: &SourceRow, reserve_pill: bool| {
        let (bg, fg, word_bg) = match row.kind {
            '+' => (Some(pp.src_add_bg), pp.add_ink, pp.src_add_word),
            '-' => (Some(pp.src_del_bg), pp.del_ink, pp.src_del_word),
            _ => (None, p.ink, gpui::transparent_black()),
        };
        let sign = if row.kind == '=' { " " } else if row.kind == '+' { "+" } else { "-" };
        let old_str = row.old_no.map_or_else(String::new, |n| n.to_string());
        let new_str = row.new_no.map_or_else(String::new, |n| n.to_string());
        let text_el: AnyElement = if row.line.is_empty() {
            div().child(" ").into_any_element()
        } else if row.words.is_empty() {
            div().child(row.line.clone()).into_any_element()
        } else {
            let hl: Vec<_> = row
                .words
                .iter()
                .cloned()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(word_bg),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            StyledText::new(row.line.clone())
                .with_highlights(hl)
                .into_any_element()
        };

        div()
            .w_full()
            .flex()
            .items_start()
            .when_some(bg, |d, c| d.bg(c))
            .font(mono.clone())
            .text_size(px(SOURCE_FONT_SIZE))
            .line_height(px(SOURCE_LINE_H))
            .text_color(fg)
            .child(
                div()
                    .flex_none()
                    .w(px(LINE_NO_W))
                    .pr(px(space::S2))
                    .flex()
                    .justify_end()
                    .text_color(p.muted)
                    .font_features(tabular_nums())
                    .child(old_str),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(LINE_NO_W))
                    .pr(px(space::S2))
                    .flex()
                    .justify_end()
                    .text_color(p.muted)
                    .font_features(tabular_nums())
                    .child(new_str),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(SIGN_W))
                    .text_color(p.muted)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(px(if reserve_pill { space::S6 * 2.0 + space::S3 } else { space::S2 }))
                    .child(text_el),
            )
    };

    let body: AnyElement = match item {
        SourceItem::Context(row) => paint_row(row, false).into_any_element(),
        SourceItem::Gap => div()
            .w_full()
            .py(px(space::S1))
            .pl(px(LINE_NO_W * 2.0 + SIGN_W))
            .bg(p.panel)
            .font(mono)
            .text_size(px(SOURCE_FONT_SIZE))
            .line_height(px(SOURCE_LINE_H))
            .text_color(p.muted)
            .child("⋯")
            .into_any_element(),
        SourceItem::Hunk {
            changes,
            state,
            rows,
            ..
        } => {
            let is_cur = changes.contains(&shown_at);
            let rejected = *state == Some(ChangeState::Rejected);
            let pill = state.and_then(|st| state_pill(st, cx));
            let first_ch = changes.first().copied();
            let mut hunk = div()
                .id(SharedString::from(format!("proposal-src-hunk:{ix}")))
                .w_full()
                .relative()
                .border_l_2()
                .border_color(if is_cur { p.accent } else { gpui::transparent_black() })
                .when_some(first_ch, |d, ch| {
                    d.cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(ch, cx)))
                });
            let mut rows_col = div().w_full().flex().flex_col();
            for (r_ix, row) in rows.iter().enumerate() {
                rows_col = rows_col.child(paint_row(row, pill.is_some() && r_ix == 0));
            }
            if rejected {
                rows_col = rows_col.opacity(0.5);
            }
            hunk = hunk.child(rows_col);
            if let Some(pill) = pill {
                hunk = hunk.child(
                    div()
                        .absolute()
                        .top(px(space::S1))
                        .right(px(space::S2))
                        .child(pill),
                );
            }
            hunk.into_any_element()
        }
    };

    let card_frame = div()
        .w_full()
        .max_w(px(SOURCE_MAX_W))
        .bg(p.paper)
        .border_l_1()
        .border_r_1()
        .border_color(p.line)
        .when(is_first, |d| {
            d.border_t_1().rounded_t(px(radius::MD)).pt(px(space::S1))
        })
        .when(is_last, |d| {
            d.border_b_1().rounded_b(px(radius::MD)).pb(px(space::S1))
        })
        .overflow_hidden()
        .child(body);

    div()
        .w_full()
        .flex()
        .justify_center()
        .child(card_frame)
        .into_any_element()
}

fn render_change_rail(
    total_rows: usize,
    change_row: &[usize],
    change_kinds: &[ChangeKind],
    states: &[ChangeState],
    shown_at: usize,
    rail_height: Rc<Cell<f32>>,
    weak: &WeakEntity<Shell>,
) -> AnyElement {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let height = rail_height.get().max(120.0);
    let denom = total_rows.max(1) as f32;
    let mark_h = (height / denom).clamp(space::S1, space::S5);

    let mut track = div()
        .id("proposal-rail")
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(space::S3));

    for (i, &row_ix) in change_row.iter().enumerate() {
        let state = states.get(i).copied().unwrap_or(ChangeState::Pending);
        let kind = change_kinds.get(i).copied().unwrap_or(ChangeKind::Add);
        let is_cur = i == shown_at;
        let top = ((row_ix as f32 / denom) * (height - mark_h)).max(0.0);
        let bar_col = bar_color_for(kind, state == ChangeState::Rejected, pp, p);
        let mut mark = div()
            .id(SharedString::from(format!("proposal-rail-mark:{i}")))
            .absolute()
            .top(px(top))
            .right(px(if is_cur { 0.0 } else { space::INSET_HAIR }))
            .w(px(if is_cur { space::S2 } else { space::S1 }))
            .h(px(mark_h))
            .rounded(px(space::INSET_HAIR))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(click_shell(weak, move |s, _, cx| s.go_to_proposal_change(i, cx)));
        mark = match state {
            ChangeState::Accepted => mark.bg(pp.add_bar.opacity(0.45)),
            ChangeState::Rejected => mark.bg(p.muted.opacity(0.45)),
            ChangeState::Pending => mark.bg(bar_col),
        };
        track = track.child(mark);
    }

    track.into_any_element()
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
        };
        let cfg_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(|window, cx| {
            Shell::new(None, Default::default(), style, "test", 100, cfg_path, window, cx)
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
        assert_eq!(rej_b.size, size(px(REJECT_MENU_W), px(layout::ROW_H * 2.0 + space::S1 * 2.0)));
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
        let style = crate::initial_text_style(&crate::settings::current(), 1280.0);
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(open), Default::default(), style, "test-proposals-peek", 100, settings_path, window, cx)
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
