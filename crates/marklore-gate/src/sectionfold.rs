//! Section folding in Read mode, as Electron's reading view folds a note
//! (`renderMarkdown`'s `.note-section` wrapping in `src/markdown.js`, the
//! click targets in `src/app.js`, levels in `foldActive`, styles in
//! `src/style.css`): every top-level heading but the note's title opens a
//! section running to the next heading of its level or higher. A section
//! folds by its marker (the triangle left of the heading), its rail (the
//! line under the marker) or, folded, by the "N 块" after the heading;
//! `Alt+Shift+[` / `Alt+Shift+]` fold and unfold a level. Folds are kept per
//! note by heading id while the tab is open (Electron's `doc.folds`), through
//! mode switches, and shown only in Read mode (Edit mode shows no folds).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
#[cfg(feature = "shot")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(feature = "shot")]
static EDITOR_RENDER_COUNT: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "shot")]
pub(crate) fn editor_render_count() -> u64 {
    EDITOR_RENDER_COUNT.load(Ordering::Relaxed)
}

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, DispatchPhase, Entity, Hitbox, HitboxBehavior,
    Hsla, ListState, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, Pixels, Point,
    Window, canvas, div, fill, point, px, size, svg,
};
use marklore_core::{Block, RawKind};
use marklore_core::edit::TextPath;
use marklore_core::footnotes::FootnoteIndex;

use crate::editor::Editor;
use crate::motion::{self, CHEVRON, HoverVisual, OverlayKey};

/// Electron refuses to unfold a level that would show more than this many
/// sections (`MAX_FOLD_NEXT_ROWS`).
pub const MAX_NEXT_ROWS: usize = 300;

/// `--section-inset`: nested sections indent their body by 18 px (`src/style.css`).
const NESTED_INSET: f32 = 18.0;
/// `--section-axis`: the marker and rail centre, left of the heading text.
const AXIS: f32 = 13.0;
/// The marker's and the rail's hit box (`.fold`, `.section-rail`: 24 px).
const HIT: f32 = 24.0;
const HALF_HIT: f32 = HIT / 2.0;
/// The marker's triangle box (`.fold::after`: 12 px).
const MARK: f32 = 12.0;
/// The rail's line starts this far below the marker's centre.
const RAIL_GAP: f32 = 12.0;
/// Room above a thematic break's stroke, in ems of the body text (as
/// `rawdraw::render_rule`'s padding).
const RULE_PAD_EM: f32 = 0.35;
/// The radius of the bend where a rail turns into the break that ends its
/// section (`--rail-bend`).
const RAIL_BEND: f32 = 6.0;
/// How far the bend (drawn by the break) reaches up over the end of the line.
const BEND_OVERLAP: f32 = 2.0;
/// How far the hover tint runs along that break before it fades out
/// (`hr::after { width: 6em }`), in ems of the body text.
const RAIL_FADE_EM: f32 = 6.0;
/// A folded section's rail: a dashed stub this tall (`height: 12px`).
const STUB: f32 = 12.0;
const DASH: f32 = 2.0;
const DASH_STEP: f32 = 5.0;
/// `.prose .fold::before`: the hover wash, 3 px inside the hit box, 5 px corners.
const WASH_INSET: f32 = 3.0;
const WASH_RADIUS: f32 = 5.0;
/// `.section-summary`: 11 px UI text, `margin-left: 0.85em` of the heading.
const SUMMARY_PX: f32 = 11.0;
const SUMMARY_GAP_EM: f32 = 0.85;
/// `--section-node-center: 0.65em` of the heading.
const NODE_EM: f32 = 0.65;

// `.fold::after` right-pointing triangle, rotated around the rail axis.
const TRI_RIGHT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M4 2.5 10 6 4 9.5Z"/></svg>"#;
const SECTION_TRI_DOWN: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M9.5 4 6 10 2.5 4Z"/></svg>"#;

/// One section: its heading block, the blocks it runs to, its parent.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub head: usize,
    pub level: u8,
    /// One past its last block.
    pub end: usize,
    /// Electron's `data-fold-key`: the heading's id.
    pub key: String,
    pub parent: Option<usize>,
    /// Sections around it (0: top level).
    pub depth: usize,
    /// "N 块": blocks under it, a nested section counting its own blocks
    /// (not its heading), link-target-only blocks not at all.
    pub blocks: usize,
    /// The thematic break that ends it, when a rail turns into that break
    /// (`Sections::join_breaks`).
    closing: Option<ClosingBreak>,
}

/// A thematic break that is the last block of one or more sections.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClosingBreak {
    block: usize,
    rail: BreakRail,
}

/// What the rail of a section does at the break that ends it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum BreakRail {
    /// Turns into the break: the outermost section that ends there.
    Joins,
    /// Stops at the text above: the sections inside that one.
    Stops,
    /// As `Stops`, but only the heading is above: there is no rail to draw.
    Bare,
}

/// The sections of a note.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sections {
    pub list: Vec<Section>,
    /// Per top-level block: the innermost section holding it (a heading's
    /// own section for its heading).
    pub owner: Vec<Option<usize>>,
}

impl Sections {
    /// `heads`: the top-level section headings (block, level, id) in order;
    /// `counted`: whether a block counts in "N 块".
    pub fn build(heads: &[(usize, u8, String)], blocks: usize, counted: impl Fn(usize) -> bool) -> Sections {
        let mut list: Vec<Section> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for (block, level, key) in heads {
            while let Some(&top) = stack.last() {
                if list[top].level < *level {
                    break;
                }
                list[top].end = *block;
                stack.pop();
            }
            list.push(Section {
                head: *block,
                level: *level,
                end: blocks,
                key: key.clone(),
                parent: stack.last().copied(),
                depth: stack.len(),
                blocks: 0,
                closing: None,
            });
            stack.push(list.len() - 1);
        }
        let mut owner = vec![None; blocks];
        for (i, s) in list.iter().enumerate() {
            for o in owner.iter_mut().take(s.end.min(blocks)).skip(s.head) {
                *o = Some(i);
            }
        }
        let heads_at: HashSet<usize> = list.iter().map(|s| s.head).collect();
        for s in list.iter_mut() {
            s.blocks = (s.head + 1..s.end.min(blocks)).filter(|&b| !heads_at.contains(&b) && counted(b)).count();
        }
        Sections { list, owner }
    }

    /// Finds the thematic breaks that end sections and the rail each joins:
    /// that of the outermost section ending there, which the level of the next
    /// heading decides (the end of the note ends them all). Never the rail of
    /// the heading right above the break. Link targets and definitions, which
    /// are not shown in their place, count as nothing. In a piece of a note
    /// (`partial`), a break that a section missing from it may end on as well
    /// joins none.
    pub(crate) fn join_breaks(&mut self, doc: &marklore_core::Document, footnotes: &FootnoteIndex, partial: bool) {
        for own in 0..self.list.len() {
            let (head, end) = (self.list[own].head, self.list[own].end);
            let next = self.list.get(own + 1).map(|n| (n.head, n.level));
            if next.is_some_and(|(at, _)| at < end) {
                continue; // Its last block is in a section nested in it.
            }
            let mut body = (head + 1..end)
                .rev()
                .filter(|&b| !footnotes.is_def_block(b) && !crate::sections::is_anchor(&doc.blocks[b].block));
            let Some(block) =
                body.next().filter(|&b| matches!(doc.blocks[b].block, Block::Raw { kind: RawKind::Rule, .. }))
            else {
                continue;
            };
            let under_heading = body.next().is_none();
            let ending: Vec<usize> = std::iter::successors(Some(own), |&s| self.list[s].parent)
                .take_while(|&s| self.list[s].end == end)
                .collect();
            if under_heading && ending.len() == 1 {
                continue;
            }
            let outer = &self.list[ending[ending.len() - 1]];
            if partial && outer.parent.is_none() && next.is_none_or(|(_, level)| level < outer.level) {
                continue;
            }
            for (i, &s) in ending.iter().enumerate() {
                let rail = if i + 1 == ending.len() {
                    BreakRail::Joins
                } else if i == 0 && under_heading {
                    BreakRail::Bare
                } else {
                    BreakRail::Stops
                };
                self.list[s].closing = Some(ClosingBreak { block, rail });
            }
        }
    }

    /// The heading id of the section whose rail turns into the break `block`.
    #[cfg(test)]
    pub(crate) fn joined_at(&self, block: usize) -> Option<&str> {
        let joins = Some(ClosingBreak { block, rail: BreakRail::Joins });
        self.list.iter().find(|s| s.closing == joins).map(|s| s.key.as_str())
    }

    /// The sections holding block `ix`, innermost first (its own section
    /// first for a heading).
    pub fn chain(&self, ix: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = self.owner.get(ix).copied().flatten();
        while let Some(s) = at {
            out.push(s);
            at = self.list[s].parent;
        }
        out
    }

    /// Whether block `ix` is folded away: a section around it (not the one
    /// it heads) is folded.
    pub fn hidden(&self, ix: usize, folded: &HashSet<String>) -> bool {
        let mut at = self.owner.get(ix).copied().flatten();
        while let Some(s) = at {
            if self.list[s].head != ix && folded.contains(&self.list[s].key) {
                return true;
            }
            at = self.list[s].parent;
        }
        false
    }

    fn hidden_within(&self, ix: usize, stop_sec: usize, folded: &HashSet<String>) -> bool {
        let mut at = self.owner.get(ix).copied().flatten();
        while let Some(s) = at {
            if s != stop_sec && self.list[s].head != ix && folded.contains(&self.list[s].key) {
                return true;
            }
            at = self.list[s].parent;
        }
        false
    }

    /// Whether section `s` is shown (no section around it is folded).
    fn shown(&self, s: usize, folded: &HashSet<String>) -> bool {
        let mut at = self.list[s].parent;
        while let Some(p) = at {
            if folded.contains(&self.list[p].key) {
                return false;
            }
            at = self.list[p].parent;
        }
        true
    }

    /// `deepestOpenSections`: the open sections shown at the deepest depth.
    pub fn deepest_open(&self, folded: &HashSet<String>) -> Vec<usize> {
        let open: Vec<usize> = (0..self.list.len()).filter(|&s| !folded.contains(&self.list[s].key) && self.shown(s, folded)).collect();
        let Some(depth) = open.iter().map(|&s| self.list[s].depth).max() else { return Vec::new() };
        open.into_iter().filter(|&s| self.list[s].depth == depth).collect()
    }

    /// `shallowestCollapsedSections`: the folded sections shown at the
    /// shallowest depth.
    pub fn shallowest_folded(&self, folded: &HashSet<String>) -> Vec<usize> {
        let shut: Vec<usize> = (0..self.list.len()).filter(|&s| folded.contains(&self.list[s].key) && self.shown(s, folded)).collect();
        let Some(depth) = shut.iter().map(|&s| self.list[s].depth).min() else { return Vec::new() };
        shut.into_iter().filter(|&s| self.list[s].depth == depth).collect()
    }

    /// `countVisibleInnerSections`: the sections unfolding `group` would show.
    pub fn revealed_by(&self, group: &[usize], folded: &HashSet<String>) -> usize {
        fn count(map: &Sections, s: usize, folded: &HashSet<String>) -> usize {
            let kids: Vec<usize> = (0..map.list.len()).filter(|&k| map.list[k].parent == Some(s)).collect();
            kids.iter().map(|&k| 1 + if folded.contains(&map.list[k].key) { 0 } else { count(map, k, folded) }).sum()
        }
        group.iter().map(|&s| count(self, s, folded)).sum()
    }

    /// `noteFoldState`: whether a level can be unfolded and folded, plus any
    /// over-300-row count for the disabled expand tooltip.
    pub fn outline_fold_state(&self, folded: &HashSet<String>) -> OutlineFoldState {
        let group = self.shallowest_folded(folded);
        let revealed = if group.is_empty() { 0 } else { self.revealed_by(&group, folded) };
        let too_large_count = (revealed > MAX_NEXT_ROWS).then_some(revealed);
        OutlineFoldState {
            can_expand: !group.is_empty() && too_large_count.is_none(),
            can_collapse: !self.deepest_open(folded).is_empty(),
            too_large_count,
            is_index: false,
        }
    }

    /// `noteFoldState`: whether a level can be unfolded and folded.
    pub fn level_state(&self, folded: &HashSet<String>) -> (bool, bool) {
        let s = self.outline_fold_state(folded);
        (s.can_expand, s.can_collapse)
    }
}

/// What a fold step does (`foldActive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Expand,
    Collapse,
    CollapseAll,
}

/// Applies a level step; false when it changes nothing.
pub fn apply_level(map: &Sections, folded: &mut HashSet<String>, step: Level) -> bool {
    let (can_expand, can_collapse) = map.level_state(folded);
    match step {
        Level::Expand if can_expand => {
            for s in map.shallowest_folded(folded) {
                folded.remove(&map.list[s].key);
            }
            true
        }
        Level::Collapse if can_collapse => {
            for s in map.deepest_open(folded) {
                folded.insert(map.list[s].key.clone());
            }
            true
        }
        Level::CollapseAll if can_collapse => {
            for s in &map.list {
                folded.insert(s.key.clone());
            }
            true
        }
        _ => false,
    }
}

/// The outermost sections whose fold state differs between `before` and
/// `after` and whose heading is visible both before and after, with their new
/// state (`true`: open), in document order. Descendants inside a changed or
/// already-folded ancestor ride inside that ancestor's clip rather than
/// moving on their own.
pub(crate) fn changed_sections(map: &Sections, before: &HashSet<String>, after: &HashSet<String>) -> Vec<(usize, bool)> {
    map.list
        .iter()
        .enumerate()
        .filter(|&(s, sec)| {
            before.contains(&sec.key) != after.contains(&sec.key)
                && map.shown(s, before)
                && map.shown(s, after)
        })
        .map(|(s, sec)| (s, !after.contains(&sec.key)))
        .collect()
}

/// Total sections whose fold state differs between `before` and `after`, inner ones included.
pub(crate) fn changed_section_count(map: &Sections, before: &HashSet<String>, after: &HashSet<String>) -> usize {
    map.list.iter().filter(|sec| before.contains(&sec.key) != after.contains(&sec.key)).count()
}

/// Read-mode heading hover wash, drawn on `NoteHoverOverlay` when motion is enabled.
#[derive(gpui::IntoElement)]
struct SectionHeading {
    ix: usize,
    body: AnyElement,
}

impl gpui::RenderOnce for SectionHeading {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = crate::theme::palette();
        let id: gpui::ElementId = ("section-heading", self.ix).into();
        let base = div().id(id.clone()).relative().w_full().child(self.body);
        if let Some(overlay) = motion::current_hover_overlay(window) {
            let visual = HoverVisual::Wash {
                color: p.accent,
                max_alpha: 0.06,
                radius: 5.0,
                expand_x: 5.0,
                inset: 0.0,
            };
            return motion::attach_note_hover(
                base,
                &overlay,
                OverlayKey::Id(id),
                visual,
                CHEVRON,
                false,
                false,
            );
        }
        let group = gpui::SharedString::from(format!("section-heading-group-{}", self.ix));
        base.group(group.clone()).child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-WASH_RADIUS))
                .right(px(-WASH_RADIUS))
                .rounded(px(WASH_RADIUS))
                .group_hover(group, move |s| s.bg(p.accent.opacity(0.06))),
        )
    }
}

pub(crate) fn section_heading(ix: usize, body: AnyElement, folded: bool) -> AnyElement {
    if folded {
        SectionHeading { ix, body }.into_any_element()
    } else {
        div().id(("section-heading", ix)).relative().w_full().child(body).into_any_element()
    }
}

/// `sectionSummary`.
pub fn summary(count: usize) -> String {
    marklore_core::i18n::t_plural(count, "{n} 块", "{n} block", "{n} blocks")
}

/// Where a break that ends a section is: the top of its row (the end of the
/// text above) and the lower edge of what shows it, which for a section on
/// the move is that of its clip.
#[derive(Clone, Copy)]
struct BreakRow {
    top: Pixels,
    edge: Pixels,
}

/// Per-editor state for the continuous Read-mode section rail overlay.
#[derive(Default)]
struct RailLayerState {
    hot: Cell<Option<usize>>,
    tweens: RefCell<HashMap<usize, motion::Tween<f32>>>,
    tweens_doc_rev: Cell<u64>,
    head0_offset: Cell<Option<(u64, u64, u32, bool, Pixels)>>,
    head0_inner_top: Cell<Option<(u64, u64, u32, bool, Pixels)>>,
    last_block_h: Cell<Option<(u64, u64, usize, u32, Pixels)>>,
    places_rc: RefCell<Option<(u64, usize, u32, u64, Rc<Vec<crate::sections::Place>>)>>,
    folded_rc: RefCell<Option<(u64, Rc<HashSet<String>>)>>,
    control_rects: RefCell<Vec<Bounds<Pixels>>>,
    /// The breaks painted inside the clip of a moving section, by block.
    clip_breaks: RefCell<HashMap<usize, BreakRow>>,
    #[cfg(feature = "shot")]
    paint_count: Cell<usize>,
    #[cfg(feature = "shot")]
    toggles: Cell<usize>,
    #[cfg(feature = "shot")]
    last_painted_hot: Cell<Option<usize>>,
    #[cfg(feature = "shot")]
    last_painted_hot_amt: Cell<f32>,
    #[cfg(feature = "shot")]
    last_painted_max_amt: Cell<f32>,
    #[cfg(feature = "shot")]
    last_view_hitbox: RefCell<Option<Hitbox>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutlineFoldState {
    pub can_expand: bool,
    pub can_collapse: bool,
    pub too_large_count: Option<usize>,
    pub is_index: bool,
}

/// The fold state of one note.
#[derive(Default)]
pub struct FoldState {
    pub folded: HashSet<String>,
    map: Option<(u64, Rc<Sections>)>,
    hidden: Option<(u64, u64, Rc<Vec<bool>>)>,
    outline: Option<(u64, OutlineFoldState)>,
    rev: u64,
    /// The caret's block and find's current block last seen: folds open
    /// when either moves into a folded section (Electron unfolds the place
    /// it goes to).
    seen: (Option<usize>, Option<usize>),
    /// Read mode just entered: where the caret is now opens nothing.
    pub fresh: bool,
    owner_id: Cell<Option<gpui::EntityId>>,
    rails: Rc<RailLayerState>,
    /// Pre-change folded set for collapsing sections whose descendants changed
    /// fold state in the same step (e.g. Fold All), so the moving clip keeps
    /// drawing what was visible inside until the motion ends.
    clip_folded: HashMap<String, Rc<HashSet<String>>>,
    code_open: HashSet<TextPath>,
}

impl FoldState {
    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn changed(&mut self) {
        self.rev += 1;
        self.outline = None;
    }

    pub(crate) fn owner_id(&self) -> Option<gpui::EntityId> {
        self.owner_id.get()
    }

    pub(crate) fn set_owner_id(&self, id: gpui::EntityId) {
        self.owner_id.set(Some(id));
    }
}

fn guide_ink(p: &crate::theme::Palette, folded: bool, hot: bool) -> Hsla {
    if hot {
        p.accent.opacity(if folded { 0.75 } else { 0.55 })
    } else if folded {
        p.accent.opacity(0.45)
    } else {
        p.reading_ink.opacity(0.12)
    }
}

/// Builds the section map for a document, excluding headings inside folds or cells.
pub(crate) fn build_sections(doc: &marklore_core::Document) -> Sections {
    let heads = marklore_core::outline::section_headings(doc);
    let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
    Sections::build(&heads, blocks.len(), |b| !crate::sections::is_anchor(blocks[b]))
}

impl Editor {
    /// The note's sections, built again when the note changed.
    pub(crate) fn sections(&mut self) -> Rc<Sections> {
        if let Some((rev, map)) = &self.modes.folds.map {
            if *rev == self.doc_rev() {
                return map.clone();
            }
        }
        let mut map = build_sections(&self.doc);
        if self.footnotes_rev != self.doc_rev() {
            // Asked for between an edit and the next frame, which then has no index to build.
            self.footnotes = Arc::new(FootnoteIndex::build(&self.doc));
            self.footnotes_rev = self.doc_rev();
        }
        map.join_breaks(&self.doc, &self.footnotes, false);
        let map = Rc::new(map);
        self.modes.folds.map = Some((self.doc_rev(), map.clone()));
        map
    }

    /// Per top-level block, whether it is folded away (Read mode only).
    pub(crate) fn hidden_blocks(&mut self) -> Rc<Vec<bool>> {
        let map = self.sections();
        let rev = self.modes.folds.rev;
        if let Some((d, f, v)) = &self.modes.folds.hidden {
            if *d == self.doc_rev() && *f == rev {
                return v.clone();
            }
        }
        let animating = self
            .modes
            .folds
            .owner_id()
            .map(motion::fold_animating_sections)
            .unwrap_or_default();
        let v = if animating.is_empty() {
            let folded = &self.modes.folds.folded;
            Rc::new((0..self.doc.blocks.len()).map(|b| map.hidden(b, folded)).collect::<Vec<_>>())
        } else {
            let mut effective = self.modes.folds.folded.clone();
            effective.extend(animating);
            Rc::new((0..self.doc.blocks.len()).map(|b| map.hidden(b, &effective)).collect::<Vec<_>>())
        };
        self.modes.folds.hidden = Some((self.doc_rev(), rev, v.clone()));
        v
    }

    pub(crate) fn finish_fold_motions(&mut self, save_for_reversal: bool, cx: &mut Context<Self>) {
        let (ranges, had_sections) = motion::fold_finish_all(cx.entity_id(), save_for_reversal);
        if had_sections {
            self.modes.folds.clip_folded.clear();
            self.modes.folds.hidden = None;
            self.modes.folds.changed();
        }
        if self.is_index_view() {
            crate::indexview::clear_fold_motions(self);
        }
        let count = self.list.item_count();
        for r in &ranges {
            let lo = r.start.min(count);
            let hi = r.end.min(count);
            if lo < hi {
                self.list.remeasure_items(lo..hi);
            }
        }
        if !ranges.is_empty() {
            cx.notify();
        }
    }

    /// Before a Read mode frame: advances fold animations, settles folds
    /// where the caret or find went, and updates the outline's fold buttons.
    pub(crate) fn prepare_folds(&mut self, window: &mut Window, cx: &mut App) -> bool {
        #[cfg(feature = "shot")]
        EDITOR_RENDER_COUNT.fetch_add(1, Ordering::Relaxed);
        let owner = window.current_view();
        self.modes.folds.set_owner_id(owner);
        let scroll_top_ix = if motion::fold_has_active(owner) {
            self.list.logical_scroll_top().item_ix
        } else {
            0
        };
        let step = motion::fold_step(
            owner,
            self.doc_rev(),
            self.modes.mode as u8,
            scroll_top_ix,
            window,
            cx,
        );
        if !step.settled.is_empty() && !self.modes.folds.clip_folded.is_empty() {
            for k in &step.settled {
                if let motion::FoldKey::Section(key) = k {
                    self.modes.folds.clip_folded.remove(key);
                }
            }
        }
        if step.sections_settled {
            self.modes.folds.hidden = None;
            self.modes.folds.changed();
        }
        if step.scroll_adjust.abs() > 0.01 {
            self.list.scroll_by(px(step.scroll_adjust));
        }
        let count = self.list.item_count();
        for r in step.remeasure {
            let lo = r.start.min(count);
            let hi = r.end.min(count);
            if lo < hi {
                self.list.remeasure_items(lo..hi);
            }
        }
        if self.is_index_view() {
            if !step.settled.is_empty() {
                crate::indexview::settle_fold_motions(self, &step.settled);
            }
            if step.sections_settled
                && let Some(ix) = &mut self.index_view
            {
                ix.mark_dirty();
            }
            if self.modes.is_read() {
                let hit = self.find_current_block();
                let (_, old_hit) = if std::mem::take(&mut self.modes.folds.fresh) {
                    (None, hit)
                } else {
                    self.modes.folds.seen
                };
                self.modes.folds.seen = (None, hit);
                if let Some(b) = hit.filter(|_| hit != old_hit) {
                    self.reveal_block(b);
                }
                let _ = self.sections();
                self.hidden_blocks();
            }
            let outline = self.index_fold_outline_state();
            return set_outline_state(outline);
        }
        if !self.modes.is_read() {
            return set_outline_state(OutlineFoldState::default());
        }
        let caret = Some(self.caret.path.block);
        let hit = self.find_current_block();
        let (old_caret, old_hit) = if std::mem::take(&mut self.modes.folds.fresh) { (caret, hit) } else { self.modes.folds.seen };
        self.modes.folds.seen = (caret, hit);
        for (now, before) in [(caret, old_caret), (hit, old_hit)] {
            if let Some(b) = now.filter(|_| now != before) {
                self.reveal_block(b);
            }
        }
        let map = self.sections();
        self.hidden_blocks();
        let rev = self.doc_rev();
        let folds = &mut self.modes.folds;
        let outline = match folds.outline {
            Some((doc_rev, outline)) if doc_rev == rev => outline,
            _ => {
                let outline = map.outline_fold_state(&folds.folded);
                folds.outline = Some((rev, outline));
                outline
            }
        };
        set_outline_state(outline)
    }

    fn find_current_block(&self) -> Option<usize> {
        let f = self.find.as_ref()?;
        f.matches.get(f.current?).map(|m| m.block)
    }

    /// Unfolds the sections around block `b` immediately (navigation reveal: 0 ms).
    pub(crate) fn reveal_block(&mut self, b: usize) {
        let map = self.sections();
        let owner = self.modes.folds.owner_id();
        let mut changed = false;
        for s in map.chain(b) {
            if map.list[s].head != b {
                let key = &map.list[s].key;
                if self.modes.folds.folded.remove(key) {
                    changed = true;
                }
                if let Some(o) = owner
                    && motion::fold_cancel(o, &motion::FoldKey::Section(key.clone())).is_some()
                {
                    self.modes.folds.clip_folded.remove(key);
                    changed = true;
                }
            }
        }
        if changed {
            self.folds_changed(&map);
        }
    }

    pub(crate) fn is_code_open(&self, path: &TextPath) -> bool {
        self.modes.folds.code_open.contains(path)
    }

    pub(crate) fn set_code_open(&mut self, path: &TextPath, open: bool) -> bool {
        if open {
            self.modes.folds.code_open.insert(path.clone())
        } else {
            self.modes.folds.code_open.remove(path)
        }
    }

    /// Instant navigation reveal (DESIGN.md §9): opens every enclosing heading
    /// section (including `path.block` when it heads a folded section),
    /// `<details>`, and collapsed long code block along `path`, cancelling any
    /// active fold animation at 0 ms. Returns whether any fold changed or was
    /// snapped from mid-motion.
    pub(crate) fn reveal_path_for_navigation(&mut self, path: &TextPath) -> bool {
        if path.block >= self.doc.blocks.len() {
            return false;
        }
        let owner = self.modes.folds.owner_id();
        let mut changed = false;
        let mut sections_changed = false;
        if self.modes.is_read() {
            let map = self.sections();
            for s in map.chain(path.block) {
                let key = &map.list[s].key;
                if self.modes.folds.folded.remove(key) {
                    sections_changed = true;
                }
                if let Some(o) = owner
                    && motion::fold_cancel(o, &motion::FoldKey::Section(key.clone())).is_some()
                {
                    self.modes.folds.clip_folded.remove(key);
                    sections_changed = true;
                }
            }
            if sections_changed {
                self.folds_changed(&map);
                changed = true;
            }
        }
        let mut remeasure_block = false;
        if self.doc.reveal_folds(path) {
            remeasure_block = true;
            changed = true;
        }
        if let Some(o) = owner {
            for anc in crate::links::enclosing_details_paths(path) {
                if motion::fold_cancel(o, &motion::FoldKey::Details(anc)).is_some() {
                    remeasure_block = true;
                    changed = true;
                }
            }
        }
        if !self.editable {
            let code_path = TextPath { cell: None, ..path.clone() };
            if let Some(cb) = self.doc.code_at(&code_path)
                && !crate::rawdraw::codetoolbar::display_lang_label(&cb.params)
                    .eq_ignore_ascii_case("mermaid")
                && crate::rawdraw::codetoolbar::code_fold_lines(&cb.text).is_some()
            {
                if self.modes.folds.code_open.insert(code_path.clone()) {
                    remeasure_block = true;
                    changed = true;
                }
                if let Some(o) = owner
                    && motion::fold_cancel(o, &motion::FoldKey::Code(code_path)).is_some()
                {
                    remeasure_block = true;
                    changed = true;
                }
            }
        }
        if remeasure_block && !sections_changed && path.block < self.list.item_count() {
            self.list.remeasure_items(path.block..path.block + 1);
        }
        changed
    }

    pub(crate) fn nav_anchor_reveal_path(
        &self,
        anchor: &crate::history::NavAnchor,
        item_ix: usize,
    ) -> TextPath {
        if let Some(p) = &anchor.caret_path
            && p.block == item_ix
        {
            return p.clone();
        }
        if anchor.offset_y > 0.5
            && matches!(
                self.doc.blocks.get(item_ix).map(|e| &e.block),
                Some(Block::Details { .. })
            )
        {
            return TextPath {
                block: item_ix,
                steps: vec![marklore_core::edit::Step::Details(1)],
                cell: None,
            };
        }
        TextPath::top(item_ix)
    }

    fn folds_changed(&mut self, _map: &Sections) {
        self.modes.folds.changed();
        self.modes.folds.hidden = None;
        if let Some(ix) = &mut self.index_view {
            ix.mark_dirty();
        }
        let n = self.list.item_count();
        if n > 0 {
            self.list.remeasure_items(0..n);
        }
    }

    fn section_open_height_hint(
        &self,
        map: &Sections,
        sec_ix: usize,
        folded_before: &HashSet<String>,
        viewport_h: f32,
    ) -> Option<f32> {
        let sec = map.list.get(sec_ix)?;
        let mut sum = 0.0f32;
        for j in (sec.head + 1)..sec.end.min(self.doc.blocks.len()) {
            let hidden = map.hidden_within(j, sec_ix, folded_before);
            if hidden || self.block_has_no_row_height(j) {
                continue;
            }
            if let Some((_, h)) = self.list.item_span(j) {
                let pad = f32::from(self.last_visible_bottom_pad(j));
                sum += (f32::from(h) - pad).max(0.0);
                if sum >= viewport_h {
                    return Some(viewport_h);
                }
            } else {
                return Some(viewport_h);
            }
        }
        (sum > 0.5).then_some(sum)
    }

    fn apply_section_toggle(&mut self, map: &Sections, s: usize, cx: &mut Context<Self>) {
        let Some(sec) = map.list.get(s) else { return };
        let owner = cx.entity_id();
        self.modes.folds.set_owner_id(owner);
        let key = sec.key.clone();
        let target_expanded = self.modes.folds.folded.contains(&key);
        let before = self.modes.folds.folded.clone();
        if target_expanded {
            self.modes.folds.folded.remove(&key);
        } else {
            self.modes.folds.folded.insert(key.clone());
        }
        self.modes.folds.clip_folded.remove(&key);
        for inner in map.list.iter().skip(s + 1) {
            if inner.head >= sec.end {
                break;
            }
            motion::fold_cancel(owner, &motion::FoldKey::Section(inner.key.clone()));
            self.modes.folds.clip_folded.remove(&inner.key);
        }
        let viewport_h = self
            .viewport_h
            .max(f32::from(self.list.viewport_bounds().size.height))
            .max(motion::FOLD_SHORT_PX);
        let in_index = self.is_index_view();
        let (clip_slots, open_h) = if target_expanded {
            (Vec::new(), None)
        } else if in_index {
            let (slots, h) = self.collect_section_clip_slots_for(&sec.key, sec.head, sec.end);
            (slots, h.map(|v| v.min(viewport_h)))
        } else {
            (Vec::new(), self.section_open_height_hint(map, s, &before, viewport_h))
        };
        let head_item = if in_index {
            self.block_to_list_item(sec.head).unwrap_or(sec.head)
        } else {
            sec.head
        };
        motion::fold_set_anchor(owner, head_item);
        let settle_range = if in_index {
            head_item..(head_item + 1)
        } else if target_expanded {
            sec.head..sec.end
        } else {
            sec.head..(sec.head + 1)
        };
        let animating = motion::fold_start(
            owner,
            self.doc_rev(),
            self.modes.mode as u8,
            motion::FoldKey::Section(key.clone()),
            target_expanded,
            head_item,
            settle_range,
            0.0,
            open_h,
            viewport_h,
            motion::enabled(cx),
        );
        if animating && !target_expanded && in_index {
            self.insert_section_fold_clip(key, clip_slots);
        }
        self.modes.folds.changed();
        self.modes.folds.hidden = None;
        if in_index {
            if let Some(ix) = &mut self.index_view {
                ix.section_fold_anchor = Some(sec.head);
                ix.mark_dirty();
            }
            let count = self.list.item_count();
            if head_item < count {
                self.list.remeasure_items(head_item..head_item + 1);
            }
        } else {
            let count = self.list.item_count();
            let hi = if animating && target_expanded {
                (sec.head + 1).min(count)
            } else {
                sec.end.min(count)
            };
            if sec.head < hi {
                self.list.remeasure_items(sec.head..hi);
            }
        }
        cx.notify();
    }

    /// A click on a section's marker, rail or summary.
    pub(crate) fn toggle_section(&mut self, s: usize, cx: &mut Context<Self>) {
        let map = self.sections();
        self.apply_section_toggle(&map, s, cx);
    }

    /// `Alt+Shift+[` / `Alt+Shift+]` and the outline's buttons (Read mode).
    pub(crate) fn fold_level(&mut self, step: Level, cx: &mut Context<Self>) -> bool {
        if self.is_index_view() {
            return self.index_fold_level(step, cx);
        }
        self.fold_section_level(step, cx)
    }

    /// Starts fold motions for the outermost sections whose fold state changed
    /// between `before` and `self.modes.folds.folded`. Collapsing parents whose
    /// descendants also changed keep drawing `before` until they settle.
    fn animate_section_changes(&mut self, map: &Rc<Sections>, before: &HashSet<String>, cx: &mut Context<Self>) {
        let changed = changed_sections(map, before, &self.modes.folds.folded);
        let owner = cx.entity_id();
        self.modes.folds.set_owner_id(owner);
        if changed.is_empty() {
            if *before != self.modes.folds.folded {
                let active = motion::fold_animating_sections(owner);
                if !active.is_empty() {
                    let before_rc = Rc::new(before.clone());
                    for k in active {
                        if self.modes.folds.folded.contains(&k) {
                            self.modes.folds.clip_folded.entry(k).or_insert_with(|| before_rc.clone());
                        }
                    }
                }
                self.modes.folds.changed();
                self.modes.folds.hidden = None;
                cx.notify();
            }
            return;
        }
        let in_index = self.is_index_view();
        let changed_count = changed_section_count(map, before, &self.modes.folds.folded);
        if !motion::fold_is_bulk(changed_count) && motion::enabled(cx) {
            let viewport_h = self
                .viewport_h
                .max(f32::from(self.list.viewport_bounds().size.height))
                .max(motion::FOLD_SHORT_PX);
            let top_ix = self.list.logical_scroll_top().item_ix;
            let item_of = |ed: &Editor, b: usize| {
                if in_index {
                    ed.block_to_list_item(b).unwrap_or(b)
                } else {
                    b
                }
            };
            let anchor_head = changed
                .iter()
                .map(|&(s, _)| map.list[s].head)
                .find(|&h| item_of(self, h) >= top_ix)
                .unwrap_or(map.list[changed[0].0].head);
            motion::fold_set_anchor(owner, item_of(self, anchor_head));
            let mode_tag = self.modes.mode as u8;
            let before_rc = Rc::new(before.clone());
            let mut min_head = self.list.item_count();
            let mut max_end = 0usize;
            for (s, target_expanded) in changed {
                let sec = &map.list[s];
                let mut inner_changed = false;
                for inner in map.list.iter().skip(s + 1).take_while(|inner| inner.head < sec.end) {
                    motion::fold_cancel(owner, &motion::FoldKey::Section(inner.key.clone()));
                    self.modes.folds.clip_folded.remove(&inner.key);
                    inner_changed |= before.contains(&inner.key) != self.modes.folds.folded.contains(&inner.key);
                }
                self.modes.folds.clip_folded.remove(&sec.key);
                let head_item = item_of(self, sec.head);
                min_head = min_head.min(head_item);
                let (clip_slots, open_h) = if target_expanded {
                    (Vec::new(), None)
                } else if in_index {
                    let (slots, h) = self.collect_section_clip_slots_for(&sec.key, sec.head, sec.end);
                    (slots, h.map(|v| v.min(viewport_h)))
                } else {
                    (Vec::new(), self.section_open_height_hint(map, s, before, viewport_h))
                };
                let (end_for_remeasure, settle_range) = if in_index {
                    (head_item + 1, head_item..(head_item + 1))
                } else if target_expanded {
                    (sec.head + 1, sec.head..sec.end)
                } else {
                    (sec.end, sec.head..(sec.head + 1))
                };
                max_end = max_end.max(end_for_remeasure);
                let animating = motion::fold_start(
                    owner,
                    self.doc_rev(),
                    mode_tag,
                    motion::FoldKey::Section(sec.key.clone()),
                    target_expanded,
                    head_item,
                    settle_range,
                    0.0,
                    open_h,
                    viewport_h,
                    true,
                );
                if animating && !target_expanded {
                    if in_index {
                        self.insert_section_fold_clip(sec.key.clone(), clip_slots);
                    }
                    if inner_changed {
                        self.modes.folds.clip_folded.insert(sec.key.clone(), before_rc.clone());
                    }
                }
            }
            self.modes.folds.changed();
            self.modes.folds.hidden = None;
            // The rebuilt list drops the rows of the sections that fold, so
            // the folds and the anchor move to their rows there (#T327).
            if in_index
                && let Some(ix) = &mut self.index_view
            {
                ix.section_fold_anchor = Some(anchor_head);
                ix.mark_dirty();
            }
            let count = self.list.item_count();
            let hi = max_end.min(count);
            if min_head < hi {
                self.list.remeasure_items(min_head..hi);
            }
        } else {
            motion::fold_finish_all(owner, false);
            self.modes.folds.clip_folded.clear();
            self.folds_changed(map);
        }
        cx.notify();
    }

    /// Fold or unfold one heading-section level (shared by normal notes and Read-mode index pages).
    pub(crate) fn fold_section_level(&mut self, step: Level, cx: &mut Context<Self>) -> bool {
        if !self.modes.is_read() {
            return false;
        }
        let map = self.sections();
        let before = self.modes.folds.folded.clone();
        if !apply_level(&map, &mut self.modes.folds.folded, step) {
            return false;
        }
        self.animate_section_changes(&map, &before, cx);
        true
    }

    /// Returns the cached `Sections` map when it matches `self.doc_rev()`.
    pub(crate) fn cached_sections(&self) -> Option<Rc<Sections>> {
        self.modes
            .folds
            .map
            .as_ref()
            .filter(|(rev, _)| *rev == self.doc_rev())
            .map(|(_, m)| m.clone())
    }

    /// Whether top-level block `ix` is folded away in this frame (as
    /// `prepare_folds` found at its start).
    pub(crate) fn folded_away(&self, ix: usize) -> bool {
        if !self.modes.is_read() {
            return false;
        }
        match &self.modes.folds.hidden {
            Some((d, f, v)) if *d == self.doc_rev() && *f == self.modes.folds.rev => v.get(ix).copied().unwrap_or(false),
            _ => false,
        }
    }

    /// After a folded heading (painted after it, where it was laid out): "N 块",
    /// or the clipping animation container while the section is collapsing/expanding.
    pub(crate) fn section_summary(&self, this: &Entity<Editor>, ix: usize) -> Option<AnyElement> {
        if !self.modes.is_read() {
            return None;
        }
        let (_, map) = self.modes.folds.map.as_ref()?;
        let s = map.owner.get(ix).copied().flatten().filter(|&s| map.list[s].head == ix)?;
        let sec = &map.list[s];
        let fold_key = motion::FoldKey::Section(sec.key.clone());
        if let Some(frame) = motion::fold_state(this.entity_id(), &fold_key) {
            return Some(
                SectionFoldMotionElement {
                    ed: this.clone(),
                    sec_ix: s,
                    head: ix,
                    key: sec.key.clone(),
                    frame,
                }
                .into_any_element(),
            );
        }
        let heading_px = f32::from(self.style.heading(sec.level).size);
        self.modes
            .folds
            .folded
            .contains(&sec.key)
            .then(|| summary_canvas(this.clone(), s, ix, sec.blocks, false, heading_px))
    }

    /// Whether this block heads a Read section and whether it is collapsed.
    pub(crate) fn section_heading_folded(&self, ix: usize) -> Option<bool> {
        if !self.modes.is_read() {
            return None;
        }
        let (_, map) = self.modes.folds.map.as_ref()?;
        let sec = &map.list[map.owner.get(ix).copied().flatten()?];
        (sec.head == ix).then(|| self.modes.folds.folded.contains(&sec.key))
    }

        /// The markers and folded-section summaries drawn with top-level block `ix`
    /// in Read mode; nothing in the other modes. Section rails are painted once
    /// across the viewport by `render_section_rails`.
    pub(crate) fn section_decor(
        &self,
        this: &Entity<Editor>,
        ix: usize,
        place: crate::sections::Place,
        window: &Window,
        _cx: &App,
    ) -> (Vec<AnyElement>, Option<crate::rawdraw::RuleJoin>) {
        crate::rawdraw::set_active_doc_ctx(
            Some(std::sync::Arc::clone(self.doc.ref_defs_arc())),
            Some(std::sync::Arc::clone(&self.footnotes)),
            self.modes.is_read(),
        );
        if !self.modes.is_read() {
            return Default::default();
        }
        let Some((_, map)) = self.modes.folds.map.as_ref() else { return Default::default() };
        let Some(inner) = map.owner.get(ix).copied().flatten() else { return Default::default() };
        let p = crate::theme::palette();
        let folded = &self.modes.folds.folded;
        let overlay = motion::current_hover_overlay(window);
        let mut out = Vec::new();
        let paint_rev = self.doc_rev();
        let fold_rev = self.modes.folds.rev;
        let is_first_item = if self.is_index_view() {
            self.index_view
                .as_ref()
                .and_then(|iv| iv.block_to_first_item.get(ix).copied())
                == Some(0)
        } else {
            ix == 0
        };
        if is_first_item {
            let rails = self.modes.folds.rails.clone();
            let settings_rev = crate::settings::revision();
            let inset_bits = f32::from(self.note_top_inset).to_bits();
            let has_bc_bar = self.has_breadcrumb_bar();
            out.push(
                canvas(
                    move |b, _, _| {
                        rails.head0_inner_top.set(Some((
                            paint_rev,
                            settings_rev,
                            inset_bits,
                            has_bc_bar,
                            b.top(),
                        )));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .into_any_element(),
            );
        }
        if !self.footnotes.is_empty() && (ix + 1..self.doc.blocks.len()).all(|j| self.folded_away(j)) {
            let rails = self.modes.folds.rails.clone();
            let body_bits = f32::from(self.style.size).to_bits();
            out.push(
                canvas(
                    move |b, _, _| {
                        rails.last_block_h.set(Some((paint_rev, fold_rev, ix, body_bits, b.size.height)));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .into_any_element(),
            );
        }
        for s in std::iter::successors(Some(inner), |&s| map.list[s].parent) {
            let sec = &map.list[s];
            if sec.head != ix {
                continue;
            }
            let is_folded = folded.contains(&sec.key);
            let axis = place.indent - AXIS;
            let node = place.space_above + NODE_EM * f32::from(self.style.heading(sec.level).size);
            let marker = if is_folded { p.accent } else { p.muted };
            let mark_ed = this.clone();
            let mut marker_btn = div()
                .id(("section-fold", s))
                .absolute()
                .left(px(axis - HALF_HIT))
                .top(px(node - HALF_HIT))
                .size(px(HIT))
                .cursor_pointer()
                .child(
                    div()
                        .absolute()
                        .left(px(HALF_HIT - MARK / 2.0))
                        .top(px(HALF_HIT - MARK / 2.0))
                        .size(px(MARK))
                        .child(motion::disclosure(("section-fold-arrow", s), !is_folded, move |_| {
                            svg().data(TRI_RIGHT).size(px(MARK)).text_color(marker)
                        })),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| mark_ed.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.toggle_section(s, cx);
                    }
                }));
            if let Some(overlay) = &overlay {
                let wkey = OverlayKey::Tag(("section-fold", s).into(), "wash");
                marker_btn = motion::attach_note_hover(
                    marker_btn,
                    overlay,
                    wkey,
                    HoverVisual::Wash {
                        color: p.accent,
                        max_alpha: 0.10,
                        radius: WASH_RADIUS,
                        expand_x: 0.0,
                        inset: WASH_INSET,
                    },
                    CHEVRON,
                    false,
                    false,
                );
            } else {
                marker_btn = marker_btn.child(
                    div()
                        .absolute()
                        .top(px(WASH_INSET))
                        .left(px(WASH_INSET))
                        .right(px(WASH_INSET))
                        .bottom(px(WASH_INSET))
                        .rounded(px(WASH_RADIUS))
                        .hover(move |st| st.bg(p.accent.opacity(0.10))),
                );
            }
            out.push(marker_btn.into_any_element());
        }
        (out, None)
    }

    pub(crate) fn section_rail_contains(&self, pos: Point<Pixels>) -> bool {
        self.modes.is_read()
            && self
                .modes
                .folds
                .rails
                .control_rects
                .borrow()
                .iter()
                .any(|b| b.contains(&pos))
    }

    /// Continuous Read-mode section guide lines, closing `<hr>` bends, and
    /// hover-tinted open arrows painted once above the virtualised block list.
    /// Also attaches a zero-paint input guard while any fold motion is active.
    pub(crate) fn render_section_rails(&self, this: &Entity<Editor>) -> Option<AnyElement> {
        let active_fold_motion = motion::fold_has_active(this.entity_id());
        let guard_only = || active_fold_motion.then(|| fold_input_guard_element(this.clone()));
        if !self.modes.is_read() {
            return guard_only();
        }
        let Some((map_rev, map)) = self.modes.folds.map.as_ref() else { return guard_only() };
        if *map_rev != self.doc_rev() || map.list.is_empty() {
            return guard_only();
        }
        let Some((hd, hf, hidden)) = self.modes.folds.hidden.as_ref() else { return guard_only() };
        if *hd != self.doc_rev() || *hf != self.modes.folds.rev {
            return guard_only();
        }
        let body_px = f32::from(self.style.size);
        let size_bits = body_px.to_bits();
        let settings_rev = crate::settings::revision();
        let places = {
            let mut slot = self.modes.folds.rails.places_rc.borrow_mut();
            let key = (self.doc_rev(), self.places.len(), size_bits, settings_rev);
            if let Some((r, l, sb, sr, rc)) = slot.as_ref()
                && (*r, *l, *sb, *sr) == key
            {
                rc.clone()
            } else {
                let rc = Rc::new(self.places.clone());
                *slot = Some((key.0, key.1, key.2, key.3, rc.clone()));
                rc
            }
        };
        let folded = {
            let mut slot = self.modes.folds.rails.folded_rc.borrow_mut();
            if let Some((fr, rc)) = slot.as_ref()
                && *fr == self.modes.folds.rev
            {
                rc.clone()
            } else {
                let rc = Rc::new(self.modes.folds.folded.clone());
                *slot = Some((self.modes.folds.rev, rc.clone()));
                rc
            }
        };
        let block_slots = self.block_slot_ranges().map(Rc::new);
        let head_px = [1u8, 2, 3, 4, 5, 6].map(|l| f32::from(self.style.heading(l).size));
        let last_visible = if self.is_index_view() {
            self.list.item_count().checked_sub(1)
        } else {
            (0..self.doc.blocks.len()).rev().find(|&j| !self.folded_away(j))
        };
        let bottom_pad = if last_visible.is_some() {
            px((self.viewport_h * 0.25).clamp(80.0, 200.0))
        } else {
            px(0.0)
        };
        let col_w = px(crate::settings::current().column_width_px(body_px));
        let props = SectionRailProps {
            ed: this.clone(),
            list: self.list.clone(),
            smooth: self.smooth_scroll.clone(),
            sections: map.clone(),
            hidden: hidden.clone(),
            places,
            folded,
            block_slots,
            footnotes: Arc::clone(&self.footnotes),
            rails: self.modes.folds.rails.clone(),
            doc_rev: self.doc_rev(),
            fold_rev: self.modes.folds.rev,
            settings_rev,
            col_w,
            body_px,
            head_px,
            last_visible,
            bottom_pad,
            show_footnotes: !self.footnotes.is_empty() && last_visible.is_some(),
            note_top_inset: self.note_top_inset,
            has_bc_bar: self.has_breadcrumb_bar(),
            dark: crate::theme::current().is_dark(),
        };
        Some(SectionRailElement { props }.into_any_element())
    }
}

/// Horizontal bounds `(col_left, col_right)` of the centred note column inside
/// `viewport`, matching `list.px(gutter)` and `max_w(col_w)`.
fn compute_column_x(viewport: Bounds<Pixels>, col_w: Pixels, gutter: f32) -> (Pixels, Pixels) {
    let inner_w = (viewport.size.width - px(2.0 * gutter)).max(px(0.0));
    let actual_col_w = inner_w.min(col_w);
    let col_left = viewport.left() + px(gutter) + (inner_w - actual_col_w) / 2.0;
    (col_left, col_left + actual_col_w)
}

/// Last visible block index in `sec` (skipping folded, footnote-def, and
/// anchor-only blocks), falling back to `sec.head`.
fn last_visible_in_section(sec: &Section, is_visible: impl Fn(usize) -> bool) -> usize {
    (sec.head..sec.end).rev().find(|&b| is_visible(b)).unwrap_or(sec.head)
}

#[derive(Clone, Debug)]
struct RailHit {
    section: usize,
    axis_x: Pixels,
    marker_rect: Option<Bounds<Pixels>>,
    rail_rect: Bounds<Pixels>,
    body_rect: Bounds<Pixels>,
}

/// Which section (if any) is hovered at `pos`, matching Electron's
/// `.note-section` / `.section-rail` / `.fold` DOM hit regions (innermost /
/// latest section in document order wins).
fn hit_section(pos: Point<Pixels>, rails: &[RailHit], view_unoccluded: bool) -> Option<usize> {
    if !view_unoccluded {
        return None;
    }
    rails
        .iter()
        .rev()
        .find(|r| {
            r.marker_rect.is_some_and(|b| b.contains(&pos))
                || r.rail_rect.contains(&pos)
                || r.body_rect.contains(&pos)
        })
        .map(|r| r.section)
}

#[derive(Clone, Copy)]
struct RuleJoinGeom {
    hr_bounds: Bounds<Pixels>,
    reach: f32,
}

struct RailGeom {
    hit: RailHit,
    folded: bool,
    animating: bool,
    line_top: Pixels,
    line_bottom: Pixels,
    marker_y: Option<Pixels>,
    rule_join: Option<RuleJoinGeom>,
    hit_top: Pixels,
    hit_bottom: Pixels,
}

struct DrawnRail {
    hit: RailHit,
    folded: bool,
    animating: bool,
    line_top: Pixels,
    line_bottom: Pixels,
    marker_y: Option<Pixels>,
    rule_join: Option<RuleJoinGeom>,
    rail_hitbox: Option<Hitbox>,
}

#[allow(clippy::too_many_arguments)]
fn collect_rail_geoms(
    viewport: Bounds<Pixels>,
    vis: std::ops::Range<usize>,
    col_left: Pixels,
    col_right: Pixels,
    sections: &Sections,
    hidden: &[bool],
    places: &[crate::sections::Place],
    folded: &HashSet<String>,
    animating_sections: &HashSet<String>,
    clip_breaks: &HashMap<usize, BreakRow>,
    footnotes: &FootnoteIndex,
    block_slots: Option<&[Option<(usize, usize)>]>,
    head0_extra: Pixels,
    last_foot_h: Option<Pixels>,
    body_px: f32,
    head_px: [f32; 6],
    last_visible: Option<usize>,
    bottom_pad: Pixels,
    item_span: impl Fn(usize) -> Option<(Pixels, Pixels)>,
) -> Vec<RailGeom> {
    let slot_range = |b: usize| -> Option<(usize, usize)> {
        match block_slots {
            Some(map) => map.get(b).copied().flatten(),
            None => Some((b, b)),
        }
    };
    // Where the break ending `sec` is in the clip of the section on the move
    // that ends there too. A row left over from an earlier move is not read,
    // nor is any for a section whose own heading is in the clip.
    let clip_row = |sec: &Section| {
        let block = sec.closing?.block;
        let moving = !animating_sections.is_empty()
            && !hidden.get(sec.head).copied().unwrap_or(false)
            && sections.chain(block).into_iter().map(|a| &sections.list[a]).any(|a| {
                a.closing.is_some_and(|c| c.block == block) && animating_sections.contains(&a.key)
            });
        if moving { clip_breaks.get(&block).copied() } else { None }
    };
    let mut out = Vec::new();
    for (s, sec) in sections.list.iter().enumerate() {
        let Some((head_slot, _)) = slot_range(sec.head) else {
            continue;
        };
        if head_slot >= vis.end {
            break;
        }
        if !sections.shown(s, folded) || hidden.get(sec.head).copied().unwrap_or(false) {
            continue;
        }
        let is_folded = folded.contains(&sec.key);
        let is_animating = animating_sections.contains(&sec.key);
        let head_place = places.get(sec.head).copied().unwrap_or_default();
        let axis_x = col_left + px(head_place.indent - AXIS);
        let head_extra = if head_slot == 0 { head0_extra } else { px(0.0) };
        let (marker_y, sec_top, line_top, head_span) = if head_slot >= vis.start && head_slot < vis.end {
            let Some((hy, hh)) = item_span(head_slot) else { continue };
            let my = hy
                + head_extra
                + px(head_place.space_above
                    + NODE_EM * head_px[(sec.level.clamp(1, 6) - 1) as usize]);
            let st = hy + head_extra + px(head_place.space_above);
            (Some(my), st, my + px(RAIL_GAP), Some((hy, hh)))
        } else if is_folded {
            continue;
        } else {
            (None, viewport.top(), viewport.top(), None)
        };
        let (line_bottom, sec_bottom, break_row) = if is_folded {
            let Some((hy, hh)) = head_span else { continue };
            let pad = if Some(head_slot) == last_visible { bottom_pad } else { px(0.0) };
            let sb = (hy + hh - pad).max(line_top + px(STUB));
            let lb = if is_animating { sb } else { line_top + px(STUB) };
            let row = if is_animating { clip_row(sec) } else { None };
            (lb, sb, row)
        } else {
            let last_ix = last_visible_in_section(sec, |b| {
                !hidden.get(b).copied().unwrap_or(false)
                    && !footnotes.is_def_block(b)
                    && !places.get(b).is_some_and(|p| p.anchor)
                    && slot_range(b).is_some()
            });
            let last_slot = slot_range(last_ix).map_or(head_slot, |(_, l)| l);
            if last_slot < vis.start {
                continue;
            }
            if last_slot >= vis.end {
                (viewport.bottom(), viewport.bottom(), None)
            } else {
                let span = if last_slot == head_slot { head_span } else { item_span(last_slot) };
                let Some((ly, lh)) = span else { continue };
                let pad = if Some(last_slot) == last_visible { bottom_pad } else { px(0.0) };
                let last_extra = if last_slot == 0 { head0_extra } else { px(0.0) };
                let bottom = if Some(last_slot) == last_visible {
                    last_foot_h.map_or(ly + lh - pad, |h| ly + last_extra + h)
                } else {
                    ly + lh
                };
                let row = if sec.closing.is_some_and(|c| c.block == last_ix) {
                    Some(BreakRow { top: ly, edge: bottom })
                } else {
                    clip_row(sec)
                };
                (bottom, bottom, row)
            }
        };
        let (line_bottom, sec_bottom, rule_join) = match sec.closing.zip(break_row) {
            Some((c, row)) if c.rail == BreakRail::Joins => {
                let place = places.get(c.block).copied().unwrap_or_default();
                let stroke_y = row.top + px(place.space_above + RULE_PAD_EM * body_px);
                if stroke_y + px(1.0) <= row.edge.min(line_bottom) {
                    let hr_left = col_left + px(place.indent);
                    let hr_w = (col_right - hr_left).max(px(0.0));
                    let rj = RuleJoinGeom {
                        hr_bounds: Bounds::new(point(hr_left, stroke_y), size(hr_w, px(1.0))),
                        reach: place.indent - (head_place.indent - AXIS) + 0.5,
                    };
                    (stroke_y, sec_bottom, Some(rj))
                } else {
                    // The clip's edge covers the break: down to that edge.
                    (line_bottom, sec_bottom, None)
                }
            }
            // The rail and the area that points at this section stop above
            // the break. Pointing at the break points at the section it is
            // joined to, so the line and that rail share one tint.
            Some((_, row)) => {
                let stop = row.top.min(line_bottom);
                (stop, stop, None)
            }
            None => (line_bottom, sec_bottom, None),
        };
        let bare = (!is_folded || is_animating) && sec.closing.is_some_and(|c| c.rail == BreakRail::Bare);
        let line_bottom = if bare { line_top } else { line_bottom };
        let hit_top = marker_y
            .map_or(viewport.top(), |my| my + px(HALF_HIT))
            .max(viewport.top());
        let hit_bottom = line_bottom.min(viewport.bottom());
        let body_top = sec_top.max(viewport.top());
        let body_bottom = sec_bottom.min(viewport.bottom()).max(body_top);
        let marker_rect = marker_y.map(|my| {
            Bounds::from_corners(
                point(axis_x - px(HALF_HIT), my - px(HALF_HIT)),
                point(axis_x + px(HALF_HIT), my + px(HALF_HIT)),
            )
        });
        let rail_rect = Bounds::from_corners(
            point(axis_x - px(HALF_HIT), body_top),
            point(axis_x + px(HALF_HIT), body_bottom),
        );
        let box_left = col_left + px((head_place.indent - NESTED_INSET).max(0.0));
        let body_rect = Bounds::from_corners(point(box_left, body_top), point(col_right, body_bottom));
        let mut out_push_geom = |g: RailGeom| g;
        let _ = &mut out_push_geom;
        out.push(RailGeom {
            hit: RailHit {
                section: s,
                axis_x,
                marker_rect,
                rail_rect,
                body_rect,
            },
            folded: is_folded,
            animating: is_animating,
            line_top,
            line_bottom,
            marker_y,
            rule_join,
            hit_top,
            hit_bottom,
        });
    }
    out
}

struct SectionRailProps {
    ed: Entity<Editor>,
    list: ListState,
    // Replaced alongside `Editor::list` whenever the list is rebuilt (`ListState` has no `PartialEq`).
    smooth: Rc<crate::smooth_scroll::SmoothScroller>,
    sections: Rc<Sections>,
    hidden: Rc<Vec<bool>>,
    places: Rc<Vec<crate::sections::Place>>,
    folded: Rc<HashSet<String>>,
    block_slots: Option<Rc<Vec<Option<(usize, usize)>>>>,
    footnotes: Arc<FootnoteIndex>,
    rails: Rc<RailLayerState>,
    doc_rev: u64,
    fold_rev: u64,
    settings_rev: u64,
    col_w: Pixels,
    body_px: f32,
    head_px: [f32; 6],
    last_visible: Option<usize>,
    bottom_pad: Pixels,
    show_footnotes: bool,
    note_top_inset: Pixels,
    has_bc_bar: bool,
    dark: bool,
}

impl PartialEq for SectionRailProps {
    fn eq(&self, other: &Self) -> bool {
        self.ed == other.ed
            && Rc::ptr_eq(&self.smooth, &other.smooth)
            && Rc::ptr_eq(&self.sections, &other.sections)
            && Rc::ptr_eq(&self.hidden, &other.hidden)
            && Rc::ptr_eq(&self.places, &other.places)
            && Rc::ptr_eq(&self.folded, &other.folded)
            && self.block_slots == other.block_slots
            && Arc::ptr_eq(&self.footnotes, &other.footnotes)
            && Rc::ptr_eq(&self.rails, &other.rails)
            && self.doc_rev == other.doc_rev
            && self.fold_rev == other.fold_rev
            && self.settings_rev == other.settings_rev
            && self.col_w == other.col_w
            && self.body_px == other.body_px
            && self.head_px == other.head_px
            && self.last_visible == other.last_visible
            && self.bottom_pad == other.bottom_pad
            && self.show_footnotes == other.show_footnotes
            && self.note_top_inset == other.note_top_inset
            && self.has_bc_bar == other.has_bc_bar
            && self.dark == other.dark
    }
}

struct SectionRailView {
    props: Rc<RefCell<SectionRailProps>>,
}

impl SectionRailView {
    fn new(props: Rc<RefCell<SectionRailProps>>) -> Self {
        Self { props }
    }
}

#[derive(gpui::IntoElement)]
struct SectionRailElement {
    props: SectionRailProps,
}

impl gpui::RenderOnce for SectionRailElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = Rc::as_ptr(&self.props.rails) as usize;
        div().absolute().inset_0().child(
            motion::keyed_view(("section-rails-view", key).into(), window, cx, SectionRailView::new, self.props),
        )
    }
}

impl gpui::Render for SectionRailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            ed,
            list,
            sections,
            hidden,
            places,
            folded,
            block_slots,
            footnotes,
            rails_state,
            doc_rev,
            fold_rev,
            settings_rev,
            col_w,
            body_px,
            head_px,
            last_visible,
            bottom_pad,
            show_footnotes,
            note_top_inset,
            has_bc_bar,
        ) = {
            let p = self.props.borrow();
            (
                p.ed.clone(),
                p.list.clone(),
                p.sections.clone(),
                p.hidden.clone(),
                p.places.clone(),
                p.folded.clone(),
                p.block_slots.clone(),
                p.footnotes.clone(),
                p.rails.clone(),
                p.doc_rev,
                p.fold_rev,
                p.settings_rev,
                p.col_w,
                p.body_px,
                p.head_px,
                p.last_visible,
                p.bottom_pad,
                p.show_footnotes,
                p.note_top_inset,
                p.has_bc_bar,
            )
        };
        let view_id = cx.entity_id();
        let prepaint_list = list;
        let prepaint_state = rails_state.clone();
        let prepaint_sections = sections;
        let prepaint_hidden = hidden;
        let prepaint_places = places;
        let prepaint_folded = folded;
        let prepaint_block_slots = block_slots;
        let prepaint_footnotes = footnotes;
        let inset_bits = f32::from(note_top_inset).to_bits();
        let body_bits = body_px.to_bits();
        let prepaint_ed_id = ed.entity_id();
        canvas(
            move |_, window, _| {
                let viewport = prepaint_list.viewport_bounds();
                if viewport.size.height <= px(0.0) {
                    return None;
                }
                // Subscribe to list scroll offsets even when no section head/end is laid out.
                let _ = prepaint_list.logical_scroll_top();
                let vis = prepaint_list.laid_out_item_range();
                if vis.is_empty() {
                    return None;
                }
                let view_hitbox = window.insert_hitbox(viewport, HitboxBehavior::Normal);
                #[cfg(feature = "shot")]
                {
                    *prepaint_state.last_view_hitbox.borrow_mut() = Some(view_hitbox.clone());
                }
                let (col_left, col_right) =
                    compute_column_x(viewport, col_w, crate::shell_style::space::S6);
                let sf = window.scale_factor();
                if let Some((r, sr, ib, bc, inner_top)) = prepaint_state.head0_inner_top.take()
                    && r == doc_rev
                    && sr == settings_rev
                    && ib == inset_bits
                    && bc == has_bc_bar
                    && let Some((y0, _)) = prepaint_list.item_span_snapped(0, sf)
                {
                    prepaint_state
                        .head0_offset
                        .set(Some((r, sr, ib, bc, inner_top - y0)));
                }
                let fallback_head0 = fallback_head0_extra(note_top_inset, has_bc_bar);
                let head0_extra = prepaint_state
                    .head0_offset
                    .get()
                    .filter(|&(r, sr, ib, bc, _)| {
                        r == doc_rev && sr == settings_rev && ib == inset_bits && bc == has_bc_bar
                    })
                    .map_or(fallback_head0, |(_, _, _, _, off)| off);
                let last_foot_h = last_visible.and_then(|lv| {
                    show_footnotes
                        .then(|| {
                            prepaint_state
                                .last_block_h
                                .get()
                                .filter(|&(r, f, i, b, _)| {
                                    r == doc_rev && f == fold_rev && i == lv && b == body_bits
                                })
                                .map(|(_, _, _, _, h)| h)
                        })
                        .flatten()
                });
                let animating_sections = motion::fold_animating_sections(prepaint_ed_id);
                let geoms = collect_rail_geoms(
                    viewport,
                    vis,
                    col_left,
                    col_right,
                    &prepaint_sections,
                    &prepaint_hidden,
                    &prepaint_places,
                    &prepaint_folded,
                    &animating_sections,
                    &prepaint_state.clip_breaks.borrow(),
                    &prepaint_footnotes,
                    prepaint_block_slots.as_deref().map(Vec::as_slice),
                    head0_extra,
                    last_foot_h,
                    body_px,
                    head_px,
                    last_visible,
                    bottom_pad,
                    |ix| prepaint_list.item_span_snapped(ix, sf),
                );
                let out: Vec<DrawnRail> = geoms
                    .into_iter()
                    .map(|g| {
                        let hit_rect = if g.hit_bottom > g.hit_top {
                            Some(Bounds::from_corners(
                                point(g.hit.axis_x - px(HALF_HIT), g.hit_top),
                                point(g.hit.axis_x + px(HALF_HIT), g.hit_bottom),
                            ))
                        } else {
                            None
                        };
                        let rail_hitbox = hit_rect.map(|rb| window.insert_hitbox(rb, HitboxBehavior::Normal));
                        DrawnRail {
                            hit: g.hit,
                            folded: g.folded,
                            animating: g.animating,
                            line_top: g.line_top,
                            line_bottom: g.line_bottom,
                            marker_y: g.marker_y,
                            rule_join: g.rule_join,
                            rail_hitbox,
                        }
                    })
                    .collect();
                Some((viewport, view_hitbox, out))
            },
            move |_, state, window, cx| {
                let Some((viewport, view_hitbox, rails)) = state else {
                    rails_state.hot.set(None);
                    rails_state.control_rects.borrow_mut().clear();
                    #[cfg(feature = "shot")]
                    {
                        if rails_state.last_painted_hot.get().is_some() {
                            rails_state.toggles.set(rails_state.toggles.get() + 1);
                            rails_state.last_painted_hot.set(None);
                        }
                        rails_state.paint_count.set(rails_state.paint_count.get() + 1);
                        rails_state.last_painted_hot_amt.set(0.0);
                        rails_state.last_painted_max_amt.set(0.0);
                    }
                    return;
                };
                // Record view_hitbox as a retained hover dependency so closing an
                // occluding overlay under a still pointer repaints, while using
                // should_handle_scroll so wheel hover_freeze never drops the tint.
                let _ = view_hitbox.is_hovered(window);
                let hits: Vec<RailHit> = rails.iter().map(|r| r.hit.clone()).collect();
                {
                    let mut rects = rails_state.control_rects.borrow_mut();
                    rects.clear();
                    for r in &rails {
                        if let Some(mr) = r.hit.marker_rect {
                            rects.push(mr);
                        }
                        if r.rail_hitbox.is_some() {
                            rects.push(r.hit.rail_rect);
                        }
                    }
                }
                let hot = hit_section(
                    window.mouse_position(),
                    &hits,
                    view_hitbox.should_handle_scroll(window),
                );
                rails_state.hot.set(hot);

                let animate = motion::enabled(cx);
                let mut any_running = false;
                let mut amounts: Vec<f32> = Vec::with_capacity(rails.len());
                if animate {
                    // Section indices survive a fold and its settlement. Keep
                    // the current hover tint across both layout revisions.
                    if rails_state.tweens_doc_rev.replace(doc_rev) != doc_rev {
                        rails_state.tweens.borrow_mut().clear();
                    }
                    let any_need_tick = {
                        let tweens = rails_state.tweens.borrow();
                        let hot_needs = hot.is_some_and(|s| tweens.get(&s).is_none_or(|tw| !tw.settled(1.0)));
                        hot_needs
                            || tweens.iter().any(|(&s, tw)| {
                                let target = if hot == Some(s) { 1.0 } else { 0.0 };
                                !tw.settled(target)
                            })
                    };
                    if any_need_tick {
                        let tick = motion::frame_tick(window, cx);
                        let mut tweens = rails_state.tweens.borrow_mut();
                        let mut keep: Vec<usize> = Vec::new();
                        for r in &rails {
                            let s = r.hit.section;
                            let target = if hot == Some(s) { 1.0 } else { 0.0 };
                            let (amount, running) = if let Some(tw) = tweens.get_mut(&s) {
                                tw.sample_immediate(
                                    target,
                                    tick,
                                    (CHEVRON, motion::EASE),
                                    motion::mix_number,
                                    || format!("section-rail-{s}"),
                                )
                            } else if target > 0.0 {
                                let mut tw = motion::Tween::new(0.0);
                                let res = tw.sample_immediate(
                                    1.0,
                                    tick,
                                    (CHEVRON, motion::EASE),
                                    motion::mix_number,
                                    || format!("section-rail-{s}"),
                                );
                                tweens.insert(s, tw);
                                res
                            } else {
                                (0.0, false)
                            };
                            any_running |= running;
                            if hot == Some(s) || running || amount > 0.0 {
                                keep.push(s);
                            }
                            amounts.push(amount);
                        }
                        for (&s, tw) in tweens.iter_mut() {
                            if !rails.iter().any(|r| r.hit.section == s) {
                                let target = if hot == Some(s) { 1.0 } else { 0.0 };
                                let (a, running) = tw.sample_immediate(
                                    target,
                                    tick,
                                    (CHEVRON, motion::EASE),
                                    motion::mix_number,
                                    || format!("section-rail-{s}"),
                                );
                                any_running |= running;
                                if hot == Some(s) || running || a > 0.0 {
                                    keep.push(s);
                                }
                            }
                        }
                        tweens.retain(|s, _| keep.contains(s));
                        if any_running {
                            window.request_animation_frame();
                        }
                    } else {
                        for r in &rails {
                            amounts.push(if hot == Some(r.hit.section) { 1.0 } else { 0.0 });
                        }
                    }
                } else {
                    for r in &rails {
                        amounts.push(if hot == Some(r.hit.section) { 1.0 } else { 0.0 });
                    }
                }
                #[cfg(feature = "shot")]
                {
                    if hot != rails_state.last_painted_hot.get() {
                        rails_state.toggles.set(rails_state.toggles.get() + 1);
                        rails_state.last_painted_hot.set(hot);
                    }
                    rails_state.paint_count.set(rails_state.paint_count.get() + 1);
                    let hot_amt = hot
                        .and_then(|s| rails.iter().zip(amounts.iter()).find(|(r, _)| r.hit.section == s).map(|(_, &a)| a))
                        .unwrap_or(0.0);
                    let max_amt = amounts.iter().copied().fold(0.0_f32, f32::max);
                    rails_state.last_painted_hot_amt.set(hot_amt);
                    rails_state.last_painted_max_amt.set(max_amt);
                }

                let p = crate::theme::palette();
                let s = window.scale_factor();
                let dev = |v: f32| {
                    let x = v * s;
                    (x.abs() - 0.5).ceil().copysign(x)
                };
                let log = |d: f32| px(d / s);
                window.with_content_mask(Some(ContentMask { bounds: viewport }), |window| {
                    for (r, amount) in rails.iter().zip(amounts.iter().copied()) {
                        let live_ink = motion::mix_color(
                            guide_ink(p, r.folded, false),
                            guide_ink(p, r.folded, true),
                            amount,
                        );
                        let line_x = f32::from(r.hit.axis_x) - 0.5;
                        let (x0, x1) = (dev(line_x), dev(line_x + 1.0).max(dev(line_x) + 1.0));
                        let (lx0, lx1) = (log(x0), log(x1));
                        if r.folded && !r.animating {
                            let mut y = 0.0;
                            while y < STUB {
                                let dy0 = r.line_top + px(y);
                                let dy1 = (dy0 + px(DASH)).min(viewport.bottom());
                                let dy0 = dy0.max(viewport.top());
                                if dy1 > dy0 {
                                    window.paint_quad(fill(
                                        Bounds::from_corners(point(lx0, dy0), point(lx1, dy1)),
                                        live_ink,
                                    ));
                                }
                                y += DASH_STEP;
                            }
                        } else if let Some(rj) = r.rule_join {
                            let y0 = dev(f32::from(rj.hr_bounds.top()));
                            let bend_line_bottom = log(y0 - (RAIL_BEND * s).round());
                            let opaque_ink = p.reading_paper.blend(live_ink);
                            let opaque_hr = p.reading_paper.blend(p.hr);
                            let top = r.line_top.max(viewport.top());
                            let bot = bend_line_bottom.min(viewport.bottom());
                            if bot > top {
                                window.paint_quad(fill(
                                    Bounds::from_corners(point(lx0, top), point(lx1, bot)),
                                    opaque_ink,
                                ));
                            }
                            crate::rawdraw::paint_rule_join(
                                rj.hr_bounds,
                                crate::rawdraw::RuleJoin {
                                    reach: rj.reach,
                                    radius: RAIL_BEND,
                                    rise: RAIL_BEND + BEND_OVERLAP,
                                    ink: opaque_ink,
                                    hr_ink: opaque_hr,
                                    fade: RAIL_FADE_EM * body_px,
                                },
                                None,
                                window,
                            );
                        } else {
                            let top = r.line_top.max(viewport.top());
                            let bot = r.line_bottom.min(viewport.bottom());
                            if bot > top {
                                window.paint_quad(fill(
                                    Bounds::from_corners(point(lx0, top), point(lx1, bot)),
                                    live_ink,
                                ));
                            }
                        }
                        if !r.folded && amount > 0.0 && let Some(my) = r.marker_y {
                            let half_mark = MARK * 0.5;
                            let tri = Bounds::new(
                                point(r.hit.axis_x - px(half_mark), my - px(half_mark)),
                                size(px(MARK), px(MARK)),
                            );
                            let _ = window.paint_svg(
                                tri,
                                "section-fold-tri-down".into(),
                                Some(SECTION_TRI_DOWN),
                                Default::default(),
                                p.accent.opacity(amount),
                                cx,
                            );
                        }
                    }
                });

                for r in &rails {
                    if let Some(hb) = &r.rail_hitbox {
                        window.set_cursor_style(gpui::CursorStyle::PointingHand, hb);
                    }
                }
                let click_rails: Vec<(usize, Hitbox)> = rails
                    .iter()
                    .filter_map(|r| {
                        r.rail_hitbox
                            .as_ref()
                            .map(|hb| (r.hit.section, hb.clone()))
                    })
                    .collect();
                if motion::fold_has_active(ed.entity_id()) {
                    install_fold_input_guard(ed.clone(), window);
                }
                let click_ed = ed.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                        return;
                    }
                    let over_details_fold = click_ed.update(cx, |e, _| {
                        e.sync_cached_hit_positions();
                        e.fold_hits.borrow().iter().any(|(_, b)| b.contains(&ev.position))
                    });
                    if over_details_fold {
                        return;
                    }
                    let hit = click_rails
                        .iter()
                        .rev()
                        .find(|(_, hb)| hb.is_hovered(window))
                        .map(|(s, _)| *s);
                    if let Some(sec_ix) = hit {
                        cx.stop_propagation();
                        click_ed.update(cx, |e, cx| {
                            if !e.preview_hit_is_stale(doc_rev) {
                                e.toggle_section(sec_ix, cx);
                            }
                        });
                    }
                });

                let move_state = rails_state.clone();
                let move_view_hb = view_hitbox;
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let now_hot = hit_section(
                        ev.position,
                        &hits,
                        move_view_hb.should_handle_scroll(window),
                    );
                    if now_hot != move_state.hot.get() {
                        move_state.hot.set(now_hot);
                        cx.notify(view_id);
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && rails_state.hot.get().is_some() {
                        rails_state.hot.set(None);
                        cx.notify(view_id);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_section_rail_line(
    joined: bool,
    bare: bool,
    heading: bool,
    is_folded: bool,
    place_indent: f32,
    top_pad: f32,
    pad_x: f32,
    axis: f32,
    node: f32,
    fill: Hsla,
    style: &crate::textblock::TextStyle,
    out: &mut Vec<AnyElement>,
) -> Option<crate::rawdraw::RuleJoin> {
    let p = crate::theme::palette();
    let mut join = None;
    let line_top = if heading { node + RAIL_GAP } else { 0.0 };
    if (heading || !is_folded) && !bare {
        let half_px = 0.5_f32;
        let line = div().absolute().left(px(axis - half_px)).top(px(line_top)).w(px(1.0));
        let rail = if is_folded {
            let mut stub = line.h(px(STUB)).flex().flex_col();
            let mut y = 0.0;
            while y < STUB {
                let dash = div().w(px(1.0)).h(px(DASH)).mb(px(DASH_STEP - DASH)).bg(fill);
                stub = stub.child(dash);
                y += DASH_STEP;
            }
            stub
        } else if joined {
            let size = f32::from(style.size);
            let stroke = top_pad + RULE_PAD_EM * size;
            let ink = p.reading_paper.blend(fill);
            join = Some(crate::rawdraw::RuleJoin {
                reach: (pad_x + place_indent) - axis + half_px,
                radius: RAIL_BEND,
                rise: RAIL_BEND + BEND_OVERLAP,
                ink,
                hr_ink: p.reading_paper.blend(p.hr),
                fade: RAIL_FADE_EM * size,
            });
            line.h(px((stroke - RAIL_BEND).max(0.0))).bg(fill)
        } else {
            line.bottom_0().bg(fill)
        };
        out.push(rail.into_any_element());
    }
    join
}

#[allow(clippy::too_many_arguments)]
fn build_section_rail(
    s: usize,
    ix: usize,
    joined: bool,
    bare: bool,
    heading: bool,
    is_folded: bool,
    place: crate::sections::Place,
    top_pad: f32,
    pad_x: f32,
    axis: f32,
    node: f32,
    fill: Hsla,
    style: &crate::textblock::TextStyle,
    rail_id: &'static str,
    on_toggle: Rc<dyn Fn(usize, &mut App)>,
    out: &mut Vec<AnyElement>,
) -> Option<crate::rawdraw::RuleJoin> {
    let join = build_section_rail_line(
        joined,
        bare,
        heading,
        is_folded,
        place.indent,
        top_pad,
        pad_x,
        axis,
        node,
        fill,
        style,
        out,
    );
    out.push(
        div()
            .id((rail_id, s * 1_000_003 + ix))
            .absolute()
            .left(px(axis - HALF_HIT))
            .top(px(if heading { top_pad } else { 0.0 }))
            .when(!(heading && is_folded), |d| d.bottom_0())
            .when(heading && is_folded, |d| d.h(px(node - top_pad + RAIL_GAP + STUB)))
            .w(px(HIT))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| on_toggle(s, cx))
            .into_any_element(),
    );
    join
}

/// Section rails, fold markers, and folded block summaries for the link preview card,
/// sharing the reader's rail layout and click-to-fold behavior.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_preview_section_decor(
    sections: &Sections,
    places: &[crate::sections::Place],
    folded: &HashSet<String>,
    ix: usize,
    place: crate::sections::Place,
    top_pad: f32,
    pad_x: f32,
    style: &crate::textblock::TextStyle,
    on_toggle: Rc<dyn Fn(usize, &mut App)>,
) -> (Vec<AnyElement>, Option<crate::rawdraw::RuleJoin>, Option<AnyElement>) {
    let p = crate::theme::palette();
    let mut out = Vec::new();
    let mut join = None;
    let mut summary_el = None;
    for s in sections.chain(ix) {
        let sec = &sections.list[s];
        let closing = sec.closing.filter(|c| c.block == ix);
        if closing.is_some_and(|c| c.rail != BreakRail::Joins) {
            continue; // Its rail stops above this break.
        }
        let is_folded = folded.contains(&sec.key);
        let bare = !is_folded && sec.closing.is_some_and(|c| c.rail == BreakRail::Bare);
        let head_place = places.get(sec.head).copied().unwrap_or_default();
        let axis = pad_x + head_place.indent - AXIS;
        let heading = sec.head == ix;
        let node = if heading {
            top_pad + NODE_EM * f32::from(style.heading(sec.level).size)
        } else {
            0.0
        };
        let fill = guide_ink(p, is_folded, false);
        if let Some(j) = build_section_rail(
            s, ix, closing.is_some(), bare, heading, is_folded, place, top_pad, pad_x, axis, node, fill, style,
            "preview-sec-rail", on_toggle.clone(), &mut out,
        ) {
            join = Some(j);
        }
        if heading {
            let click_cb = on_toggle.clone();
            let marker_color = if is_folded { p.accent } else { p.muted };
            out.push(
                div()
                    .id(("preview-sec-fold", s))
                    .absolute()
                    .left(px(axis - HALF_HIT))
                    .top(px(node - HALF_HIT))
                    .size(px(HIT))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| click_cb(s, cx))
                    .child(crate::motion::disclosure(("preview-sec-arrow", s), !is_folded, move |_| {
                        svg().data(TRI_RIGHT).size(px(MARK)).text_color(marker_color)
                    }))
                    .into_any_element(),
            );
            if is_folded {
                let sum_cb = on_toggle.clone();
                summary_el = Some(
                    div()
                        .id(("preview-sec-summary", s))
                        .flex_none()
                        .cursor_pointer()
                        .text_size(px(crate::shell_style::typography::CHROME_XS.size))
                        .text_color(p.muted)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| sum_cb(s, cx))
                        .child(summary(sec.blocks))
                        .into_any_element(),
                );
            }
        }
    }
    (out, join, summary_el)
}

/// Guide lines, closing `<hr>` bends, and static disclosure markers for
/// sections strictly inside a moving parent clip, sharing the preview's
/// per-block rail geometry.
#[allow(clippy::too_many_arguments)]
fn render_clip_section_decor(
    sections: &Sections,
    places: &[crate::sections::Place],
    clip_folded: &HashSet<String>,
    clip_sec: usize,
    ix: usize,
    head_indent: f32,
    place: crate::sections::Place,
    style: &crate::textblock::TextStyle,
    include_marker: bool,
) -> (Vec<AnyElement>, Option<crate::rawdraw::RuleJoin>) {
    let p = crate::theme::palette();
    let rel_indent = (place.indent - head_indent).max(0.0);
    let top_pad = place.space_above;
    let mut out = Vec::new();
    let mut join = None;
    for s in sections.chain(ix).into_iter().take_while(|&s| s != clip_sec) {
        let sec = &sections.list[s];
        let closing = sec.closing.filter(|c| c.block == ix);
        if closing.is_some_and(|c| c.rail != BreakRail::Joins) {
            continue;
        }
        let is_folded = clip_folded.contains(&sec.key);
        let bare = !is_folded && sec.closing.is_some_and(|c| c.rail == BreakRail::Bare);
        let s_head_indent = places.get(sec.head).map_or(0.0, |p| p.indent);
        let axis = (s_head_indent - head_indent) - AXIS;
        let heading = sec.head == ix;
        let node = if heading {
            top_pad + NODE_EM * f32::from(style.heading(sec.level).size)
        } else {
            0.0
        };
        let fill = guide_ink(p, is_folded, false);
        if let Some(j) = build_section_rail_line(
            closing.is_some(),
            bare,
            heading,
            is_folded,
            rel_indent,
            top_pad,
            0.0,
            axis,
            node,
            fill,
            style,
            &mut out,
        ) {
            join = Some(j);
        }
        if heading && include_marker {
            let marker = if is_folded { p.accent } else { p.muted };
            out.push(
                div()
                    .absolute()
                    .left(px(axis - HALF_HIT))
                    .top(px(node - HALF_HIT))
                    .size(px(HIT))
                    .child(
                        div()
                            .absolute()
                            .left(px(HALF_HIT - MARK / 2.0))
                            .top(px(HALF_HIT - MARK / 2.0))
                            .size(px(MARK))
                            .child(
                                svg()
                                    .data(if is_folded { TRI_RIGHT } else { SECTION_TRI_DOWN })
                                    .size(px(MARK))
                                    .text_color(marker),
                            ),
                    )
                    .into_any_element(),
            );
        }
    }
    (out, join)
}

/// Animated section body rendered under a heading while collapsing/expanding.
#[derive(gpui::IntoElement)]
struct SectionFoldMotionElement {
    ed: Entity<Editor>,
    sec_ix: usize,
    head: usize,
    key: String,
    frame: motion::FoldFrame,
}

impl gpui::RenderOnce for SectionFoldMotionElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ed_id = self.ed.entity_id();
        let fold_key = motion::FoldKey::Section(self.key.clone());
        let build_children = self.frame.need_measure || self.frame.cur_h > 0.5;
        // The break that ends the section says where it is in the clip, as
        // long as it is built, for the rails that end there.
        let (rails, closing) = {
            let folds = &self.ed.read(cx).modes.folds;
            let sec = folds.map.as_ref().and_then(|(_, map)| map.list.get(self.sec_ix));
            (folds.rails.clone(), sec.and_then(|sec| sec.closing).map(|c| c.block))
        };
        if let Some(block) = closing {
            rails.clip_breaks.borrow_mut().remove(&block);
        }
        let content: AnyElement = if build_children {
            let ed = self.ed.read(cx);
            let Some((_, map)) = ed.modes.folds.map.as_ref() else {
                return div().into_any_element();
            };
            let Some(sec) = map.list.get(self.sec_ix) else {
                return div().into_any_element();
            };
            crate::rawdraw::set_active_doc_ctx(
                Some(std::sync::Arc::clone(ed.doc.ref_defs_arc())),
                Some(std::sync::Arc::clone(&ed.footnotes)),
                ed.modes.is_read(),
            );
            let clip_folded: &HashSet<String> = ed
                .modes
                .folds
                .clip_folded
                .get(&self.key)
                .map_or(&ed.modes.folds.folded, |rc| &**rc);
            let head_place = ed.places.get(self.head).copied().unwrap_or_default();
            let size = f32::from(ed.style.size);
            let col_w = px(crate::settings::current().column_width_px(size));
            let win_w = px(ed.live_list_width(Some(window)) - crate::shell_style::space::S6 * 2.0);
            let eff_col_w = if win_w > px(120.0) { col_w.min(win_w) } else { col_w };
            let vp_h = ed.viewport_h.max(motion::FOLD_SHORT_PX);
            let budget_h = if self.frame.need_measure {
                vp_h + 40.0
            } else {
                (self.frame.cur_h + 48.0).min(vp_h + 40.0)
            };
            let mut col = div().w_full().flex().flex_col();
            let mut est_h = 0.0f32;
            let mut built = 0usize;
            let render_clip_block = |j: usize, est_h: f32, window: &mut Window| -> Option<(AnyElement, f32)> {
                let entry = ed.doc.blocks.get(j)?;
                let place = ed.places.get(j).copied().unwrap_or_default();
                if place.anchor || ed.footnotes.is_def_block(j) {
                    return None;
                }
                let rel_indent = (place.indent - head_place.indent).max(0.0);
                let block_w = (eff_col_w - px(place.indent)).max(px(120.0));
                let (decor, join) = render_clip_section_decor(
                    map,
                    &ed.places,
                    clip_folded,
                    self.sec_ix,
                    j,
                    head_place.indent,
                    place,
                    &ed.style,
                    true,
                );
                crate::rawdraw::RULE_JOIN.with(|rj| rj.set(join));
                let mut block_el = if self.frame.need_measure {
                    ed.render_block_node(&self.ed, &entry.block, &TextPath::top(j), block_w, window)
                } else {
                    let avail = (budget_h - est_h).max(size * 2.0);
                    crate::detailsedit::with_clip_budget(avail, || {
                        ed.render_block_node(&self.ed, &entry.block, &TextPath::top(j), block_w, window)
                    })
                };
                crate::rawdraw::RULE_JOIN.with(|rj| rj.set(None));
                let head_sec = map
                    .owner
                    .get(j)
                    .copied()
                    .flatten()
                    .filter(|&s| map.list[s].head == j);
                if let Some(s) = head_sec {
                    block_el = section_heading(j, block_el, clip_folded.contains(&map.list[s].key));
                }
                let nested_summary = head_sec.and_then(|s| {
                    let sec = &map.list[s];
                    clip_folded.contains(&sec.key).then(|| {
                        let heading_px = f32::from(ed.style.heading(sec.level).size);
                        summary_canvas(self.ed.clone(), s, j, sec.blocks, false, heading_px)
                    })
                });
                let place_break = (closing == Some(j)).then(|| {
                    let rails = rails.clone();
                    canvas(
                        move |b, window, _| {
                            let row = BreakRow { top: b.top(), edge: window.content_mask().bounds.bottom() };
                            rails.clip_breaks.borrow_mut().insert(j, row);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                });
                let el = div()
                    .w_full()
                    .relative()
                    .pt(px(place.space_above))
                    .pl(px(rel_indent))
                    .children(decor)
                    .child(block_el)
                    .children(nested_summary)
                    .children(place_break)
                    .into_any_element();
                let body_h = crate::sections::block_height_hint_for(
                    &entry.block,
                    TextPath::top(j),
                    size,
                    ed.style.line_height,
                    f32::from(block_w),
                    &|p, src| crate::rawdraw::codetoolbar::code_drawn_height_cap(ed, ed_id, p, src, size),
                );
                Some((el, place.space_above + body_h))
            };
            if ed.is_index_view()
                && let Some(clip_slots) = ed.index_view.as_ref().and_then(|ix| ix.fold_clips.get(&fold_key))
                && !clip_slots.is_empty()
            {
                for slot in clip_slots {
                    if est_h >= budget_h && built >= 1 {
                        break;
                    }
                    match slot {
                        crate::indexview::IndexSlot::Prose { block_ix: j, .. } => {
                            if let Some((el, h)) = render_clip_block(*j, est_h, window) {
                                col = col.child(el);
                                est_h += h;
                                built += 1;
                            }
                        }
                        other => {
                            let mut el = ed.render_section_clip_slot(&self.ed, other, eff_col_w, window, cx);
                            if let Some(j) = other.block_ix() {
                                let place = ed.places.get(j).copied().unwrap_or_default();
                                let (decor, _) = render_clip_section_decor(
                                    map,
                                    &ed.places,
                                    clip_folded,
                                    self.sec_ix,
                                    j,
                                    head_place.indent,
                                    place,
                                    &ed.style,
                                    false,
                                );
                                if !decor.is_empty() {
                                    el = div()
                                        .w_full()
                                        .relative()
                                        .children(decor)
                                        .child(el)
                                        .into_any_element();
                                }
                            }
                            col = col.child(el);
                            est_h += crate::shell_style::index_page::ROW_MIN_H;
                            built += 1;
                        }
                    }
                }
            } else {
                for j in (sec.head + 1)..sec.end.min(ed.doc.blocks.len()) {
                    if map.hidden_within(j, self.sec_ix, clip_folded) {
                        continue;
                    }
                    if est_h >= budget_h && built >= 1 {
                        break;
                    }
                    if let Some((el, h)) = render_clip_block(j, est_h, window) {
                        col = col.child(el);
                        est_h += h;
                        built += 1;
                    }
                }
            }
            col.into_any_element()
        } else {
            div().w_full().into_any_element()
        };
        let clip = motion::FoldClip::new(ed_id, fold_key, self.frame, content);
        div().w_full().child(clip).into_any_element()
    }
}

fn install_fold_input_guard(ed: Entity<Editor>, window: &mut Window) {
    let ed_mouse = ed.clone();
    window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            ed_mouse.update(cx, |e, cx| e.finish_fold_motions(true, cx));
        }
    });
    let ed_wheel = ed.clone();
    window.on_mouse_event(move |_: &gpui::ScrollEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            ed_wheel.update(cx, |e, cx| e.finish_fold_motions(false, cx));
        }
    });
    window.on_key_event(move |_: &gpui::KeyDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            ed.update(cx, |e, cx| e.finish_fold_motions(false, cx));
        }
    });
}

pub(crate) fn fold_input_guard_element(ed: Entity<Editor>) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            if motion::fold_has_active(ed.entity_id()) {
                install_fold_input_guard(ed.clone(), window);
            }
        },
    )
    .absolute()
    .size_0()
    .into_any_element()
}

/// "N 块" after a folded heading's last line, painted where the heading
/// was just laid out; a click on it unfolds the section.
fn summary_canvas(ed: Entity<Editor>, s: usize, head: usize, count: usize, lit: bool, heading_px: f32) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let (bounds, lay, paint_rev) = {
                let e = ed.read(cx);
                let Some((bounds, lay)) = e.painted.get(&TextPath::top(head)).cloned() else { return };
                (bounds, lay, e.doc_rev())
            };
            let p = crate::theme::palette();
            let font = crate::shell_style::ui_font(cx);
            #[cfg(feature = "shot")]
            crate::chromefont::record("section-summary", font.family.as_ref(), false);
            let size = px(SUMMARY_PX);
            let text: gpui::SharedString = summary(count).into();
            let run = gpui::TextRun {
                len: text.len(),
                font,
                color: if lit { p.accent } else { p.muted },
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(text, size, &[run], None);
            let end = lay.caret_rect(lay.len(), false);
            let line_h = px(SUMMARY_PX * 1.5);
            let x = bounds.origin.x + end.origin.x + px(SUMMARY_GAP_EM * heading_px);
            let y = bounds.origin.y + end.origin.y + (end.size.height - line_h) / 2.0;
            let _ = shaped.paint(point(x, y), line_h, gpui::TextAlign::Left, None, window, cx);
            let hit = Bounds { origin: point(x, y), size: gpui::size(shaped.width(), line_h) };
            let ed = ed.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Bubble && ev.button == MouseButton::Left && hit.contains(&ev.position) {
                    cx.stop_propagation();
                    ed.update(cx, |e, cx| {
                        if !e.preview_hit_is_stale(paint_rev) {
                            e.toggle_section(s, cx);
                        }
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
    .into_any_element()
}

thread_local! {
    /// Whether the active note can unfold and fold a level (the outline's buttons).
    static OUTLINE: RefCell<OutlineFoldState> = const {
        RefCell::new(OutlineFoldState {
            can_expand: false,
            can_collapse: false,
            too_large_count: None,
            is_index: false,
        })
    };
}

/// Whether it changed (the outline then draws again).
fn set_outline_state(v: OutlineFoldState) -> bool {
    OUTLINE.with(|o| std::mem::replace(&mut *o.borrow_mut(), v) != v)
}

/// `(can_expand, can_collapse)` of the active note.
#[allow(dead_code)]
pub fn outline_state() -> (bool, bool) {
    OUTLINE.with(|o| {
        let s = *o.borrow();
        (s.can_expand, s.can_collapse)
    })
}

/// Fold state of the active note for the outline header buttons and tooltip.
pub fn outline_fold_state() -> OutlineFoldState {
    OUTLINE.with(|o| *o.borrow())
}

/// `sections` in scripts: each section, its level, key, blocks, state.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn sections_state(ed: &mut Editor) -> String {
    let map = ed.sections();
    let hidden = ed.hidden_blocks();
    let shown = hidden.iter().filter(|h| !**h).count();
    let rows: Vec<String> = map
        .list
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{}:h{}@{} {} {} 块={}", // i18n-ignore
                i + 1,
                s.level,
                s.head,
                s.key,
                if ed.modes.folds.folded.contains(&s.key) { "folded" } else { "open" },
                s.blocks
            )
        })
        .collect();
    let (e, c) = map.level_state(&ed.modes.folds.folded);
    format!("mode={} shown={shown}/{} expand={e} collapse={c} [{}]", ed.modes.mode.name(), hidden.len(), rows.join(", "))
}

/// Where a section's marker is painted (`click-section` in scripts).
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn marker_point(ed: &mut Editor, s: usize, target: &str) -> Result<gpui::Point<Pixels>, String> {
    let map = ed.sections();
    let sec = map.list.get(s).ok_or_else(|| format!("no section {}", s + 1))?;
    let (bounds, lay) = ed.painted.get(&TextPath::top(sec.head)).cloned().ok_or("the heading is not painted")?;
    let node = NODE_EM * f32::from(ed.style.heading(sec.level).size);
    let axis = bounds.origin.x - px(AXIS);
    match target {
        "marker" => Ok(point(axis, bounds.origin.y + px(node))),
        "rail" => Ok(point(axis, bounds.origin.y + px(node + RAIL_GAP + STUB / 2.0))),
        "summary" => {
            let end = lay.caret_rect(lay.len(), false);
            let heading_px = f32::from(ed.style.heading(sec.level).size);
            Ok(point(bounds.origin.x + end.origin.x + px(SUMMARY_GAP_EM * heading_px + 4.0), bounds.origin.y + end.origin.y + end.size.height / 2.0))
        }
        _ => Err(format!("expected marker, rail or summary, got {target:?}")),
    }
}

/// `fold <n>` / `unfold <n>` / `unfold` in scripts.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn script_fold(ed: &mut Editor, fold: bool, arg: &str, cx: &mut Context<Editor>) -> Result<String, String> {
    let map = ed.sections();
    let arg = arg.trim();
    if arg.is_empty() {
        let before = ed.modes.folds.folded.clone();
        if fold {
            ed.modes.folds.folded.extend(map.list.iter().map(|s| s.key.clone()));
        } else {
            ed.modes.folds.folded.clear();
        }
        ed.animate_section_changes(&map, &before, cx);
    } else {
        let n: usize = arg.parse().map_err(|_| format!("bad section number {arg:?}"))?;
        let s = n.wrapping_sub(1);
        let sec = map.list.get(s).ok_or_else(|| format!("no section {n}"))?;
        let already = ed.modes.folds.folded.contains(&sec.key);
        if already != fold {
            ed.apply_section_toggle(&map, s, cx);
        }
    }
    Ok(String::new())
}

#[cfg(feature = "shot")]
fn electron_visible_geoms(ed: &mut Editor) -> (Bounds<Pixels>, Pixels, Pixels, std::ops::Range<usize>, Vec<RailGeom>) {
    let viewport = ed.list.viewport_bounds();
    let vis = ed.list.laid_out_item_range();
    let body_px = f32::from(ed.style.size);
    let col_w = px(crate::settings::current().column_width_px(body_px));
    let (col_left, col_right) = compute_column_x(viewport, col_w, crate::shell_style::space::S6);
    if viewport.size.height <= px(0.0) || vis.is_empty() || !ed.modes.is_read() {
        return (viewport, col_left, col_right, vis, Vec::new());
    }
    let sections = ed.sections();
    let hidden = ed.hidden_blocks();
    let block_slots = ed.block_slot_ranges();
    let head_px = [1u8, 2, 3, 4, 5, 6].map(|l| f32::from(ed.style.heading(l).size));
    let last_visible = if ed.is_index_view() {
        ed.list.item_count().checked_sub(1)
    } else {
        (0..ed.doc.blocks.len()).rev().find(|&j| !ed.folded_away(j))
    };
    let bottom_pad = if last_visible.is_some() {
        px((ed.viewport_h * 0.25).clamp(80.0, 200.0))
    } else {
        px(0.0)
    };
    let settings_rev = crate::settings::revision();
    let inset_bits = f32::from(ed.note_top_inset).to_bits();
    let has_bc_bar = ed.has_breadcrumb_bar();
    let body_bits = body_px.to_bits();
    let fallback_head0 = fallback_head0_extra(ed.note_top_inset, has_bc_bar);
    let head0_extra = ed
        .modes
        .folds
        .rails
        .head0_offset
        .get()
        .filter(|&(r, sr, ib, bc, _)| {
            r == ed.doc_rev() && sr == settings_rev && ib == inset_bits && bc == has_bc_bar
        })
        .map_or(fallback_head0, |(_, _, _, _, off)| off);
    let show_footnotes = !ed.footnotes.is_empty() && last_visible.is_some();
    let last_foot_h = last_visible.and_then(|lv| {
        show_footnotes
            .then(|| {
                ed.modes
                    .folds
                    .rails
                    .last_block_h
                    .get()
                    .filter(|&(r, f, i, b, _)| {
                        r == ed.doc_rev() && f == ed.modes.folds.rev && i == lv && b == body_bits
                    })
                    .map(|(_, _, _, _, h)| h)
            })
            .flatten()
    });
    let out = collect_rail_geoms(
        viewport,
        vis.clone(),
        col_left,
        col_right,
        &sections,
        &hidden,
        &ed.places,
        &ed.modes.folds.folded,
        &ed.modes.folds.owner_id().map(motion::fold_animating_sections).unwrap_or_default(),
        &ed.modes.folds.rails.clip_breaks.borrow(),
        &ed.footnotes,
        block_slots.as_deref(),
        head0_extra,
        last_foot_h,
        body_px,
        head_px,
        last_visible,
        bottom_pad,
        |ix| ed.list.item_span_snapped(ix, ed.style.dpr),
    );
    (viewport, col_left, col_right, vis, out)
}

#[cfg(feature = "shot")]
pub(crate) fn rail_hover_state(ed: &mut Editor, window: &Window, arg: &str) -> String {
    let rails = ed.modes.folds.rails.clone();
    let mode = arg.trim();
    if mode == "reset" {
        rails.toggles.set(0);
        rails.paint_count.set(0);
        return "reset".to_string();
    }
    let (viewport, col_left, col_right, vis, geoms) = electron_visible_geoms(ed);
    if mode == "geom" {
        let secs: Vec<String> = geoms
            .iter()
            .map(|g| {
                let my = g.marker_y.map_or_else(|| "-".into(), |y| format!("{:.1}", f32::from(y)));
                format!(
                    "s{}:ax={:.1}:my={my}:t={:.1}:b={:.1}",
                    g.hit.section,
                    f32::from(g.hit.axis_x),
                    f32::from(g.hit.body_rect.top()),
                    f32::from(g.hit.body_rect.bottom()),
                )
            })
            .collect();
        let blocks: Vec<String> = vis
            .clone()
            .filter_map(|ix| {
                let (y, h) = ed.list.item_span(ix)?;
                let ind = ed.places.get(ix).map_or(0.0, |p| p.indent);
                let sa = ed.places.get(ix).map_or(0.0, |p| p.space_above);
                Some(format!("b{ix}:{:.1},{:.1},i={ind:.0},sa={sa:.1}", f32::from(y), f32::from(h)))
            })
            .collect();
        return format!(
            "vp={:.1},{:.1},{:.1},{:.1} col={:.1},{:.1} secs=[{}] blocks=[{}]",
            f32::from(viewport.left()),
            f32::from(viewport.top()),
            f32::from(viewport.right()),
            f32::from(viewport.bottom()),
            f32::from(col_left),
            f32::from(col_right),
            secs.join(";"),
            blocks.join(";")
        );
    }
    let pos = window.mouse_position();
    let view_unoccluded = viewport.contains(&pos)
        && rails
            .last_view_hitbox
            .borrow()
            .as_ref()
            .is_none_or(|hb| hb.should_handle_scroll(window));
    let hits: Vec<RailHit> = geoms.iter().map(|g| g.hit.clone()).collect();
    let electron = hit_section(pos, &hits, view_unoccluded);
    let gate = rails.last_painted_hot.get();
    let fmt_opt = |v: Option<usize>| v.map_or_else(|| "-".into(), |s| s.to_string());
    format!(
        "pos={:.1},{:.1} gate={} electron={} match={} toggles={} paints={} hot_amt={:.2} max_amt={:.2}",
        f32::from(pos.x),
        f32::from(pos.y),
        fmt_opt(gate),
        fmt_opt(electron),
        usize::from(gate == electron),
        rails.toggles.get(),
        rails.paint_count.get(),
        rails.last_painted_hot_amt.get(),
        rails.last_painted_max_amt.get(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heads(spec: &[(usize, u8)]) -> Vec<(usize, u8, String)> {
        spec.iter().map(|&(b, l)| (b, l, format!("h{b}"))).collect()
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    // 0 title, 1 p, 2 ## A, 3 p, 4 ### A1, 5 p, 6 p, 7 ## B, 8 p
    fn sample() -> Sections {
        Sections::build(&heads(&[(2, 2), (4, 3), (7, 2)]), 9, |_| true)
    }

    #[test]
    fn sections_run_to_the_next_heading_of_their_level() {
        let m = sample();
        assert_eq!(m.list.len(), 3);
        assert_eq!((m.list[0].head, m.list[0].end, m.list[0].parent, m.list[0].depth), (2, 7, None, 0));
        assert_eq!((m.list[1].head, m.list[1].end, m.list[1].parent, m.list[1].depth), (4, 7, Some(0), 1));
        assert_eq!((m.list[2].head, m.list[2].end, m.list[2].parent), (7, 9, None));
        assert_eq!(m.owner, vec![None, None, Some(0), Some(0), Some(1), Some(1), Some(1), Some(2), Some(2)]);
        assert_eq!(m.chain(5), vec![1, 0]);
        assert_eq!(m.chain(1), Vec::<usize>::new());
    }

    #[test]
    fn summary_counts_blocks_not_nested_headings() {
        let m = sample();
        // A: 3, 5, 6 (A1's heading not counted); A1: 5, 6; B: 8.
        assert_eq!(m.list.iter().map(|s| s.blocks).collect::<Vec<_>>(), vec![3, 2, 1]);
        let skip_anchor = Sections::build(&heads(&[(0, 2)]), 4, |b| b != 2);
        assert_eq!(skip_anchor.list[0].blocks, 2);
        assert_eq!(summary(1), "1 块");
        assert_eq!(summary(12), "12 块");
    }

    #[test]
    fn a_shallower_heading_closes_deeper_sections() {
        // ### first, then ## : the ## is not inside the ###.
        let m = Sections::build(&heads(&[(0, 3), (2, 2), (3, 4), (5, 1)]), 7, |_| true);
        assert_eq!(m.list.iter().map(|s| (s.end, s.parent)).collect::<Vec<_>>(), vec![(2, None), (5, None), (5, Some(1)), (7, None)]);
    }

    #[test]
    fn folded_sections_hide_their_body_not_their_heading() {
        let m = sample();
        let f = set(&["h2"]);
        let hidden: Vec<bool> = (0..9).map(|b| m.hidden(b, &f)).collect();
        assert_eq!(hidden, vec![false, false, false, true, true, true, true, false, false]);
        let f = set(&["h4"]);
        let hidden: Vec<bool> = (0..9).map(|b| m.hidden(b, &f)).collect();
        assert_eq!(hidden, vec![false, false, false, false, false, true, true, false, false]);
    }

    #[test]
    fn levels_fold_deepest_open_and_unfold_shallowest_folded() {
        let m = sample();
        let mut f = HashSet::new();
        assert_eq!(m.level_state(&f), (false, true));
        assert!(apply_level(&m, &mut f, Level::Collapse));
        assert_eq!(f, set(&["h4"]));
        assert!(apply_level(&m, &mut f, Level::Collapse));
        assert_eq!(f, set(&["h4", "h2", "h7"]));
        assert_eq!(m.level_state(&f), (true, false));
        assert!(!apply_level(&m, &mut f, Level::Collapse));
        assert!(apply_level(&m, &mut f, Level::Expand));
        assert_eq!(f, set(&["h4"]));
        assert!(apply_level(&m, &mut f, Level::Expand));
        assert!(f.is_empty());
        assert!(apply_level(&m, &mut f, Level::CollapseAll));
        assert_eq!(f.len(), 3);
    }

    #[test]
    fn the_outline_buttons_fold_a_level_of_long_sections_with_motion() {
        // Three `##` sections of twelve paragraphs each: a level is three
        // targets, not a bulk fold however many blocks they hold.
        let m = Sections::build(&heads(&[(0, 2), (13, 2), (26, 2)]), 39, |_| true);
        assert!(m.list.iter().all(|s| s.blocks == 12));
        let before = HashSet::new();
        let mut f = before.clone();
        assert!(apply_level(&m, &mut f, Level::Collapse));
        let changed = changed_sections(&m, &before, &f);
        assert_eq!(changed, vec![(0, false), (1, false), (2, false)]);
        assert!(!motion::fold_is_bulk(changed.len()));
        let folded = f.clone();
        assert!(apply_level(&m, &mut f, Level::Expand));
        assert_eq!(changed_sections(&m, &folded, &f), vec![(0, true), (1, true), (2, true)]);
        // More than eight sections at once stay a bulk fold, done at once.
        let many: Vec<(usize, u8)> = (0..9).map(|k| (k * 2, 2)).collect();
        let m = Sections::build(&heads(&many), 18, |_| true);
        let mut f = HashSet::new();
        assert!(apply_level(&m, &mut f, Level::Collapse));
        assert!(motion::fold_is_bulk(changed_sections(&m, &HashSet::new(), &f).len()));
        assert!(!motion::fold_is_bulk(motion::FOLD_BULK_LIMIT));
    }

    #[test]
    fn fold_all_counts_inner_sections_against_the_bulk_limit() {
        let build = |children: usize| {
            let mut spec = vec![(0usize, 1u8)];
            for k in 0..children {
                spec.push((k + 1, 2));
            }
            Sections::build(&heads(&spec), spec.len() + 1, |_| true)
        };

        let at_limit = build(motion::FOLD_BULK_LIMIT - 1);
        let before = HashSet::new();
        let mut f = before.clone();
        assert!(apply_level(&at_limit, &mut f, Level::CollapseAll));
        assert_eq!(changed_sections(&at_limit, &before, &f), vec![(0, false)]);
        let at_limit_count = changed_section_count(&at_limit, &before, &f);
        assert_eq!(at_limit_count, motion::FOLD_BULK_LIMIT);
        assert!(!motion::fold_is_bulk(at_limit_count));

        let over_limit = build(motion::FOLD_BULK_LIMIT);
        let mut f = before.clone();
        assert!(apply_level(&over_limit, &mut f, Level::CollapseAll));
        assert_eq!(changed_sections(&over_limit, &before, &f), vec![(0, false)]);
        let over_limit_count = changed_section_count(&over_limit, &before, &f);
        assert_eq!(over_limit_count, motion::FOLD_BULK_LIMIT + 1);
        assert!(motion::fold_is_bulk(over_limit_count));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn fold_all_skips_animation_when_one_parent_has_many_children() {
        let mut src = String::from("## Top\n\n");
        for k in 0..motion::FOLD_BULK_LIMIT {
            src.push_str(&format!("### Child {k}\n\np{k}\n\n"));
        }
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            let ed = crate::editor::state_tests::test_editor("Note.md".into(), &src, cx);
            ed.update(cx, |ed, cx| {
                let owner = cx.entity_id();
                assert_eq!(ed.sections().list.len(), motion::FOLD_BULK_LIMIT + 1);
                motion::fold_record_open_height(
                    owner,
                    ed.doc_rev(),
                    motion::FoldKey::Section("top".to_string()),
                    120.0,
                );
                assert!(ed.fold_level(Level::CollapseAll, cx));
                assert!(!motion::fold_has_active(owner));
                motion::fold_finish_all(owner, false);
            });
        });
    }

    #[test]
    fn unfolding_a_level_too_large_is_refused() {
        let mut spec = vec![(0usize, 1u8)];
        for k in 0..=MAX_NEXT_ROWS {
            spec.push((k + 1, 2));
        }
        let m = Sections::build(&heads(&spec), spec.len() + 1, |_| true);
        let f = set(&["h0"]);
        assert_eq!(m.revealed_by(&m.shallowest_folded(&f), &f), MAX_NEXT_ROWS + 1);
        assert_eq!(m.level_state(&f), (false, false));
    }

    /// The sections of `src` with their breaks joined; `partial`: `src` is a piece of a note.
    fn joined_sections(src: &str, partial: bool) -> (marklore_core::Document, Sections) {
        let doc = marklore_core::Document::open(src);
        let mut map = build_sections(&doc);
        map.join_breaks(&doc, &FootnoteIndex::build(&doc), partial);
        (doc, map)
    }

    fn breaks(doc: &marklore_core::Document) -> Vec<usize> {
        (0..doc.blocks.len()).filter(|&b| matches!(doc.blocks[b].block, Block::Raw { kind: RawKind::Rule, .. })).collect()
    }

    /// The heading whose rail turns into the note's one break ("": none does),
    /// and those whose rails stop above it, innermost first ("bare": one with
    /// nothing under its heading, so without a rail).
    fn rails_at_break(src: &str, partial: bool) -> (String, Vec<String>) {
        let (doc, map) = joined_sections(src, partial);
        let ix = breaks(&doc)[0];
        let (mut joined, mut above) = (String::new(), Vec::new());
        for sec in map.chain(ix).into_iter().map(|s| &map.list[s]) {
            match sec.closing.filter(|c| c.block == ix).map(|c| c.rail) {
                Some(BreakRail::Joins) => joined += &sec.key,
                Some(BreakRail::Stops) => above.push(sec.key.clone()),
                Some(BreakRail::Bare) => above.push(format!("{} bare", sec.key)),
                None => {}
            }
        }
        (joined, above)
    }

    #[test]
    fn a_break_joins_the_rail_of_the_outermost_section_it_ends() {
        let table: &[(&str, &str, &[&str])] = &[
            // The break ends a top-level section.
            ("## top\n\np\n\n---\n\n## next\n", "top", &[]),
            ("## top\n\np\n\n---\n", "top", &[]),
            // A link target after it is no text.
            ("## top\n\np\n\n---\n\n<a id=\"x\"></a>\n\n## next\n", "top", &[]),
            // It ends nothing: no section, or more text or a nested section follows.
            ("# title\n\np\n\n---\n", "", &[]),
            ("## top\n\np\n\n---\n\np\n", "", &[]),
            ("## top\n\np\n\n---\n\n### sub\n\np\n", "", &[]),
            // It ends a nested section: same level next, higher level next, end of the note.
            ("## top\n\np\n\n### sub\n\np\n\n---\n\n### next\n", "sub", &[]),
            ("## top\n\np\n\n### sub\n\np\n\n---\n\n## next\n", "top", &["sub"]),
            ("## top\n\np\n\n### sub\n\np\n\n---\n", "top", &["sub"]),
            // The note's title is no section.
            ("# title\n\n## top\n\n### sub\n\np\n\n---\n", "top", &["sub"]),
            // A skipped level: `###` closes the `####` only.
            ("## top\n\np\n\n#### sub\n\np\n\n---\n\n### next\n", "sub", &[]),
            // `###` inside `##` inside `#` (two of them, so neither is a title).
            ("# zero\n\n# top\n\n## sub\n\n### leaf\n\np\n\n---\n\n### next\n", "leaf", &[]),
            ("# zero\n\n# top\n\n## sub\n\n### leaf\n\np\n\n---\n\n## next\n", "sub", &["leaf"]),
            ("# zero\n\n# top\n\n## sub\n\n### leaf\n\np\n\n---\n\n# next\n", "top", &["leaf", "sub"]),
            ("# zero\n\n# top\n\n## sub\n\n### leaf\n\np\n\n---\n", "top", &["leaf", "sub"]),
            // Right after a heading: never that heading's own rail.
            ("## top\n\n---\n\n## next\n", "", &[]),
            ("## top\n\np\n\n### sub\n\n---\n\n### next\n", "", &[]),
            ("## top\n\np\n\n### sub\n\n---\n\n## next\n", "top", &["sub bare"]),
            ("# zero\n\n# top\n\n## sub\n\n### leaf\n\n---\n", "top", &["leaf bare", "sub"]),
            // Two lines of link targets.
            ("## top\n\np\n\n---\n\n<a id=\"x\"></a>\n<a id=\"y\"></a>\n\n## next\n", "top", &[]),
            ("## top\n\np\n\n---\n\n<a id = \"x\"></a>\n\n## next\n", "top", &[]),
            // Definitions are not shown in their place: no text after the break,
            ("## top\n\np[^a]\n\n---\n\n[^a]: note\n\n## next\n", "top", &[]),
            ("## top\n\np\n\n### sub\n\np\n\n---\n\n[x]: https://example.org\n", "top", &["sub"]),
            // nor above it.
            ("## top[^a]\n\n[^a]: note\n\n---\n\n## next\n", "", &[]),
            ("## top\n\np\n\n### sub\n\n[x]: https://example.org\n\n---\n\n## next\n", "top", &["sub bare"]),
        ];
        for (src, joined, stopped) in table {
            let (got, above) = rails_at_break(src, false);
            assert_eq!(got, *joined, "{src}");
            assert_eq!(above, *stopped, "{src}");
        }
    }

    #[test]
    fn a_piece_of_a_note_joins_a_break_only_where_it_can_know() {
        let table: &[(&str, &str)] = &[
            // The next heading is of the outermost level that ends: no section around it does.
            ("## top\n\np\n\n---\n\n## next\n", "top"),
            // A section that stays open is in the piece.
            ("## top\n\np\n\n### sub\n\np\n\n---\n\n### next\n", "sub"),
            // A `##` above the piece would end there too.
            ("### sub\n\np\n\n---\n\n## next\n", ""),
            // The next heading is not in the piece.
            ("## top\n\np\n\n---\n", ""),
        ];
        for (src, joined) in table {
            assert_eq!(rails_at_break(src, true).0, *joined, "{src}");
            assert!(!rails_at_break(src, false).0.is_empty(), "{src}");
        }
    }

    #[test]
    fn each_break_of_a_note_joins_its_own_rail() {
        // Breaks: before any section, amid A, ending A1 and so A, ending B, right under C.
        let (doc, map) = joined_sections(
            "p\n\n---\n\n## A\n\na\n\n---\n\nb\n\n### A1\n\nc\n\n---\n\n## B\n\nd\n\n---\n\n## C\n\n---\n",
            false,
        );
        let breaks = breaks(&doc);
        assert_eq!(breaks.len(), 5);
        let closing: Vec<_> = map.list.iter().map(|s| s.closing).collect();
        assert_eq!(
            closing,
            vec![
                Some(ClosingBreak { block: breaks[2], rail: BreakRail::Joins }),
                Some(ClosingBreak { block: breaks[2], rail: BreakRail::Stops }),
                Some(ClosingBreak { block: breaks[3], rail: BreakRail::Joins }),
                None,
            ]
        );
    }

    /// Blocks 0 `## Top`, 1 p, 2 `### Before`, 3 p, 4 `### Sub`, 5 p, 6 `---`,
    /// 7 `## Next`, 8 p: the break ends Sub and Top, and joins Top's rail.
    const NESTED_BREAK: &str = "## Top\n\np\n\n### Before\n\nb\n\n### Sub\n\nq\n\n---\n\n## Next\n\nr\n";

    /// The rails of `src` in Read mode with `folded` sections, each block in a
    /// row of 100 px. `moving`: a section on the move and the height of its
    /// clip, which adds to the row of its heading.
    fn rails_of(src: &str, folded: &[&str], moving: Option<(&str, f32)>) -> (Vec<RailGeom>, Vec<crate::sections::Place>) {
        let (doc, map) = joined_sections(src, false);
        let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = crate::sections::places(&blocks, 16.0);
        let folded = set(folded);
        let animating = set(moving.map(|(key, _)| key).as_slice());
        let away: HashSet<String> = folded.union(&animating).cloned().collect();
        let hidden: Vec<bool> = (0..blocks.len()).map(|b| map.hidden(b, &away)).collect();
        let clip = moving.map(|(key, h)| (map.list.iter().find(|s| s.key == key).expect("the moving section").head, h));
        // A row in the clip is where it is in the unfolded note. Left over
        // from the last move when nothing moves.
        let rule = breaks(&doc)[0];
        let edge = clip.map_or(px(10_000.0), |(head, h)| px((head + 1) as f32 * 100.0 + h));
        let clip_breaks = HashMap::from([(rule, BreakRow { top: px(rule as f32 * 100.0), edge })]);
        let geoms = collect_rail_geoms(
            Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(900.0))),
            0..blocks.len(),
            px(60.0),
            px(740.0),
            &map,
            &hidden,
            &places,
            &folded,
            &animating,
            &clip_breaks,
            &FootnoteIndex::build(&doc),
            None,
            px(0.0),
            None,
            16.0,
            [16.0; 6],
            Some(blocks.len() - 1),
            px(0.0),
            |ix| {
                let more = clip.filter(|(head, _)| *head == ix).map_or(0.0, |(_, h)| h);
                Some((px(ix as f32 * 100.0), px(100.0 + more)))
            },
        );
        (geoms, places)
    }

    fn nested_rails(folded: &[&str]) -> (Vec<RailGeom>, Vec<crate::sections::Place>) {
        rails_of(NESTED_BREAK, folded, None)
    }

    #[test]
    fn the_outer_rail_turns_into_the_break_and_the_inner_one_stops_above_it() {
        let (rails, places) = nested_rails(&[]);
        let [top, before, sub, next] = &rails[..] else { panic!("four rails") };
        let stroke = px(600.0) + px(places[6].space_above + RULE_PAD_EM * 16.0);
        let join = top.rule_join.expect("Top's rail joins the break");
        assert_eq!(join.hr_bounds.origin, point(px(60.0 + NESTED_INSET), stroke));
        assert_eq!(join.reach, NESTED_INSET + AXIS + 0.5);
        assert_eq!(top.line_bottom, stroke);
        assert!(before.rule_join.is_none() && sub.rule_join.is_none() && next.rule_join.is_none());
        assert_eq!(sub.line_bottom, px(600.0), "Sub's rail stops where the text above the break ends");
        assert_eq!(before.line_bottom, px(400.0));

        // The text of Sub is Sub's; the break is Top's, whose rail it carries on.
        let hits: Vec<RailHit> = rails.iter().map(|r| r.hit.clone()).collect();
        assert_eq!(hit_section(point(px(400.0), px(550.0)), &hits, true), Some(2));
        assert_eq!(hit_section(point(px(400.0), stroke), &hits, true), Some(0));
        assert_eq!(hit_section(point(top.hit.axis_x, px(550.0)), &hits, true), Some(0));
    }

    #[test]
    fn folds_around_a_joined_break_keep_or_hide_the_join() {
        // Beside the break's sections: nothing changes.
        for folded in ["before", "next"] {
            let (rails, _) = nested_rails(&[folded]);
            assert!(rails[0].rule_join.is_some(), "{folded}");
            assert_eq!(rails[2].line_bottom, px(600.0), "{folded}");
        }
        // The section holding it: the break is hidden, Top's rail ends with Sub's heading.
        let (rails, _) = nested_rails(&["sub"]);
        assert!(rails.iter().all(|r| r.rule_join.is_none()));
        assert_eq!(rails[0].line_bottom, px(500.0));
        assert!(rails[2].folded);
        // The section it joins: only that heading and Next are left.
        let (rails, _) = nested_rails(&["top"]);
        assert_eq!(rails.iter().map(|r| r.hit.section).collect::<Vec<_>>(), [0, 3]);
        assert!(rails[0].folded && rails[0].rule_join.is_none());
    }

    /// Sub, whose rail stops above the break, and Top, whose rail joins it,
    /// each folding and unfolding: from the page as it is unfolded to the page
    /// as it is folded, the rails keep to the break until the clip covers it.
    #[test]
    fn rails_of_a_moving_section_end_at_the_break_in_its_clip() {
        let (still, places) = nested_rails(&[]);
        let stroke = still[0].line_bottom;
        assert!(stroke > px(630.0) && places[6].space_above > 20.0);
        for folded in [&["sub"][..], &[]] {
            let rails = |h: f32| {
                let (rails, _) = rails_of(NESTED_BREAK, folded, Some(("sub", h)));
                (rails[0].rule_join.map(|j| j.hr_bounds.top()), rails[0].line_bottom, rails[2].line_bottom)
            };
            // The clip shows q and the break: as on the page at rest.
            assert_eq!(rails(200.0), (Some(stroke), stroke, px(600.0)), "{folded:?}");
            assert_eq!(rails(f32::from(stroke) - 498.0), (Some(stroke), stroke, px(600.0)), "{folded:?}");
            // Its edge has covered the break, then the end of the text.
            assert_eq!(rails(f32::from(stroke) - 501.0), (None, stroke - px(1.0), px(600.0)), "{folded:?}");
            assert_eq!(rails(50.0), (None, px(550.0), px(550.0)), "{folded:?}");
            assert_eq!(rails(0.0).1, nested_rails(&["sub"]).0[0].line_bottom, "{folded:?}");
        }
        for folded in [&["top"][..], &[]] {
            let top = |h: f32| {
                let (rails, _) = rails_of(NESTED_BREAK, folded, Some(("top", h)));
                (rails[0].rule_join.map(|j| j.hr_bounds.top()), rails[0].line_bottom)
            };
            assert_eq!(top(600.0), (Some(stroke), stroke), "{folded:?}");
            assert_eq!(top(510.0), (None, px(610.0)), "{folded:?}");
        }
    }

    #[test]
    fn a_heading_alone_above_a_joined_break_has_no_rail() {
        // Blocks 0 `## Top`, 1 p, 2 `### Sub`, 3 `---`, 4 `## Next`.
        let src = "## Top\n\np\n\n### Sub\n\n---\n\n## Next\n";
        let cases: [(&[&str], Option<(&str, f32)>); 3] =
            [(&[], None), (&["sub"], Some(("sub", 100.0))), (&[], Some(("sub", 40.0)))];
        for (folded, moving) in cases {
            let (rails, _) = rails_of(src, folded, moving);
            assert_eq!(rails[1].line_bottom, rails[1].line_top, "{folded:?}");
            assert!(rails[1].hit_bottom <= rails[1].hit_top, "nothing to click either");
            assert!(rails[1].marker_y.is_some());
        }
        assert!(rails_of(src, &[], None).0[0].rule_join.is_some());
        // Folded, it has the stub every folded heading has.
        let (rails, _) = rails_of(src, &["sub"], None);
        assert_eq!(rails[1].line_bottom, rails[1].line_top + px(STUB));
    }

    fn text_style() -> crate::textblock::TextStyle {
        let font = gpui::font("sans");
        crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: Hsla::default(),
            muted: Hsla::default(),
            link: Hsla::default(),
            code_bg: Hsla::default(),
            caret: Hsla::default(),
            selection: Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
        }
    }

    #[test]
    fn the_preview_card_joins_a_nested_break_as_the_page_does() {
        let decor = |src: &str, ix: usize| {
            let (doc, map) = joined_sections(src, false);
            let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
            let places = crate::sections::places(&blocks, 16.0);
            let (els, join, _) = render_preview_section_decor(
                &map, &places, &HashSet::new(), ix, places[ix], places[ix].space_above, 24.0, &text_style(), Rc::new(|_, _| {}),
            );
            (els.len(), join.map(|j| j.reach))
        };
        // Beside the text: a line and a hit box for each of Top and Sub.
        assert_eq!(decor(NESTED_BREAK, 5), (4, None));
        // Beside the break: Top's alone, bending into it.
        assert_eq!(decor(NESTED_BREAK, 6), (2, Some(NESTED_INSET + AXIS + 0.5)));
        // Beside a heading: Top's line and hit box, and its own with the marker;
        // no line of its own when the break is right under it.
        assert_eq!(decor(NESTED_BREAK, 4), (5, None));
        assert_eq!(decor("## Top\n\np\n\n### Sub\n\n---\n\n## Next\n", 2), (4, None));
    }

    /// The map is kept until the note changes, and follows a change that
    /// leaves the break and all before it alone, asked for before a frame has
    /// brought the note's other indexes up to date.
    #[cfg(feature = "shot")]
    #[test]
    fn the_join_follows_an_edit_below_the_break() {
        gpui::TestAppContext::single().update(|cx| {
            let ed = crate::editor::state_tests::test_editor("Note.md".into(), NESTED_BREAK, cx);
            ed.update(cx, |ed, cx| {
                let joined = |ed: &mut Editor| ed.sections().joined_at(6).map(str::to_string);
                assert_eq!(joined(ed).as_deref(), Some("top"));
                ed.apply_document_text(NESTED_BREAK.replace("## Next", "### Next"), true, cx);
                assert_eq!(joined(ed).as_deref(), Some("sub"));
                ed.apply_document_text(NESTED_BREAK.replace("## Next", "[^a]: note\n\n## Next"), true, cx);
                assert_eq!(joined(ed).as_deref(), Some("top"));
                // The index it was found with is the one the next frame uses.
                assert_eq!(ed.footnotes_rev, ed.doc_rev());
                assert!(ed.footnotes.is_def_block(7));
            });
        });
    }

    /// A real fold, frame by frame: the corner stays where it was until the
    /// clip's edge has covered the break.
    #[cfg(feature = "shot")]
    #[test]
    fn a_folding_section_keeps_the_corner_until_its_clip_covers_the_break() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), NESTED_BREAK.into(), None, text_style(), "test", 100, Default::default(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();
        // The stroke Top's rail turns into, where that rail ends, and where Sub's does.
        let rails = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, _| {
                    let rails = electron_visible_geoms(e).4;
                    let stroke = rails[0].rule_join.map(|j| f32::from(j.hr_bounds.top()));
                    (stroke, f32::from(rails[0].line_bottom), f32::from(rails[2].line_bottom))
                })
            })
        };
        let near = |a: f32, b: f32| (a - b).abs() <= 1.0;
        let (stroke, _, stop) = rails(vcx);
        let stroke = stroke.expect("Top's rail joins the break");

        vcx.update(|_, cx| ed.update(cx, |e, cx| e.toggle_section(2, cx)));
        vcx.run_until_parked();
        let moving = |vcx: &mut gpui::VisualTestContext| vcx.update(|_, _| motion::fold_has_active(ed.entity_id()));
        assert!(moving(vcx));
        let first = rails(vcx);
        assert!(first.0.is_some_and(|y| near(y, stroke)), "the first frame keeps the corner: {first:?}, {stroke}");
        assert!(near(first.2, stop), "and Sub's rail its end: {first:?}, {stop}");

        let mut frames = 0;
        while moving(vcx) {
            assert!(frames < 400, "the fold did not end");
            frames += 1;
            let (join, top, sub) = rails(vcx);
            match join {
                Some(y) => assert!(near(y, stroke) && near(sub, stop), "frame {frames}"),
                None => assert!(top <= stroke + 2.0 && sub <= stop + 1.0, "frame {frames}: {top} {sub}"),
            }
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }
        let (join, top, _) = rails(vcx);
        assert!(join.is_none() && top < stop, "folded: the break is gone and Top's rail ends with Sub's heading");
    }

    /// An index page unfolds a section: its footnote definition, which Read
    /// mode hides, takes no room on the way, so the corner comes into view
    /// where it stays.
    #[cfg(feature = "shot")]
    #[test]
    fn an_unfolding_index_section_shows_no_definition_above_the_break() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let src = NESTED_BREAK.replace("q\n\n---", "q[^a]\n\n[^a]: note\n\n---");
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let path = std::path::Path::new("Folder").join("index.md");
            let mut ed = Editor::from_text(path, src, None, text_style(), "test", 100, Default::default(), cx);
            ed.index_view = Some(crate::indexview::IndexViewState::new());
            ed
        });
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();
        // The stroke Top's rail turns into, and whether a section is moving.
        let look = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, _| {
                    assert!(e.is_index_view() && e.footnotes.is_def_block(6));
                    let stroke = electron_visible_geoms(e).4[0].rule_join.map(|j| f32::from(j.hr_bounds.top()));
                    (stroke, motion::fold_has_active(ed.entity_id()))
                })
            })
        };
        let next_frame = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        };
        let toggle_sub = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.toggle_section(2, cx)));
            vcx.run_until_parked();
        };
        let settle = |vcx: &mut gpui::VisualTestContext| {
            let mut strokes = Vec::new();
            while look(vcx).1 {
                assert!(strokes.len() < 400, "the fold did not end");
                strokes.push(look(vcx).0);
                next_frame(vcx);
            }
            strokes
        };
        let stroke = look(vcx).0.expect("Top's rail joins the break");

        toggle_sub(vcx);
        settle(vcx);
        assert_eq!(look(vcx).0, None, "folded: the break is gone");
        toggle_sub(vcx);
        let on_the_way: Vec<f32> = settle(vcx).into_iter().flatten().collect();
        assert!(!on_the_way.is_empty(), "the corner comes into view before the unfold ends");
        let end = look(vcx).0.expect("the corner is back");
        for y in on_the_way.into_iter().chain([end]) {
            assert!((y - stroke).abs() <= 1.0, "{y}, {stroke}");
        }
    }

    /// The painted page: pointing at the joined break tints the rail it is
    /// joined to, and pointing at the text above it tints that section's own.
    #[cfg(feature = "shot")]
    #[test]
    fn pointing_at_a_nested_break_tints_the_rail_it_joins() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), NESTED_BREAK.into(), None, text_style(), "test", 100, Default::default(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();
        let (on_break, on_text) = vcx.update(|_, cx| {
            ed.update(cx, |e, _| {
                let (_, _, _, _, rails) = electron_visible_geoms(e);
                let join = rails[0].rule_join.expect("Top's rail joins the break");
                assert!(rails[2].rule_join.is_none());
                assert!(rails[2].line_bottom < join.hr_bounds.top(), "Sub's rail stops above the break");
                let text = e.painted.get(&TextPath::top(5)).expect("the text above the break is painted").0;
                assert!(rails[2].line_bottom >= text.bottom() - px(1.0));
                (join.hr_bounds.origin + point(px(40.0), px(0.5)), text.center())
            })
        });
        for (at, section) in [(on_break, 0), (on_text, 2), (on_break, 0)] {
            vcx.simulate_mouse_move(at, None, gpui::Modifiers::default());
            vcx.run_until_parked();
            let painted = vcx.update(|_, cx| ed.read(cx).modes.folds.rails.last_painted_hot.get());
            assert_eq!(painted, Some(section));
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn section_rails_follow_a_rebuilt_index_list() {
        use crate::indexview::{IndexSlot, IndexViewState};
        use crate::modes::Mode;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-rail-rebuild-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let folder = dir.0.join("Vault");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Extra.md"), "# Extra\n").unwrap();
        let mut text = String::from("# First\n\n");
        for i in 0..16 {
            text.push_str(&format!("Paragraph {i}.\n\n"));
        }
        text.push_str("# Second\n\nTarget paragraph.\n");
        let index_path = folder.join("_目录.md");
        std::fs::write(&index_path, &text).unwrap();

        let second_head = 17;
        let second_body = 18;
        let gate = crate::indexview::TestLoadGate::new();
        let gate_for_ed = gate.clone();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let win = cx.add_window(|w, cx| {
            let mut ed = Editor::from_text(
                index_path,
                text,
                None,
                text_style(),
                "test",
                100,
                Default::default(),
                cx,
            );
            let mut ix = IndexViewState::new();
            ix.test_prep_gate = Some(gate_for_ed);
            ed.index_view = Some(ix);
            ed.set_mode(Mode::Read, w, cx);
            ed
        });
        let ed = win.root(&mut cx).unwrap();
        let mut vcx = gpui::VisualTestContext::from_window(win.into(), &cx);
        vcx.simulate_resize(size(px(900.0), px(300.0)));
        // Hold the background folder read so the loading list paints first.
        vcx.executor().allow_parking();
        vcx.run_until_parked();
        vcx.executor().forbid_parking();
        let (loading_gen, slot_count) = vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert!(matches!(ix.slots.last(), Some(IndexSlot::Loading)));
            (ix.list_gen, ix.slots.len())
        });
        // Releasing the load rebuilds the list automatically with the unlisted note.
        gate.release();
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let ix = ed.read(cx).index_view.as_ref().expect("index view");
            assert!(ix.list_gen > loading_gen, "the list was not rebuilt");
            assert_eq!(ix.slots.len(), slot_count);
            assert!(matches!(
                ix.slots.last(),
                Some(IndexSlot::UnlistedHeader { count: 1, open: false })
            ));
        });

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_to(gpui::ListOffset {
                    item_ix: second_head,
                    offset_in_item: px(0.0),
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let at = vcx.update(|_, cx| {
            ed.read(cx)
                .painted
                .get(&TextPath::top(second_body))
                .expect("second body painted")
                .0
                .center()
        });
        vcx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| ed.read(cx).modes.folds.rails.last_painted_hot.get()),
            Some(1)
        );
    }

    #[test]
    fn clip_decor_draws_child_guide_lines_and_corners_inside_moving_parent() {
        let src = "## Top\n\np\n\n### Before\n\nb\n\n---\n\n### Sub\n\nq\n\n---\n\n## Next\n\nr\n";
        let (doc, map) = joined_sections(src, false);
        let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = crate::sections::places(&blocks, 16.0);
        let style = text_style();
        let decor = |folded: &HashSet<String>, ix: usize| {
            let (els, join) = render_clip_section_decor(
                &map,
                &places,
                folded,
                0,
                ix,
                places[0].indent,
                places[ix],
                &style,
                true,
            );
            (els.len(), join.map(|j| j.reach))
        };
        let open = HashSet::new();
        assert_eq!(decor(&open, 1), (0, None));
        assert_eq!(decor(&open, 2), (2, None));
        assert_eq!(decor(&open, 3), (1, None));
        assert_eq!(decor(&open, 4), (1, Some(AXIS + 0.5)));
        assert_eq!(decor(&open, 6), (1, None));
        assert_eq!(decor(&open, 7), (0, None));
        assert_eq!(decor(&set(&["before"]), 2), (2, None));

        let (outer_rails, _) = rails_of(NESTED_BREAK, &[], Some(("top", 600.0)));
        assert_eq!(
            outer_rails.iter().map(|r| r.hit.section).collect::<Vec<_>>(),
            vec![0, 3]
        );
    }

    #[test]
    fn changed_sections_returns_only_outermost_visible_changes() {
        let m = sample();
        assert_eq!(
            changed_sections(&m, &HashSet::new(), &set(&["h2", "h4", "h7"])),
            vec![(0, false), (2, false)]
        );
        assert_eq!(
            changed_sections(&m, &set(&["h2", "h4", "h7"]), &HashSet::new()),
            vec![(0, true), (2, true)]
        );
        assert_eq!(
            changed_sections(&m, &set(&["h2"]), &set(&["h2", "h4", "h7"])),
            vec![(2, false)]
        );
        assert_eq!(
            changed_sections(&m, &set(&["h4"]), &HashSet::new()),
            vec![(1, true)]
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_moving_parent_paints_child_guide_lines_and_corners_in_its_clip() {
        let src = "## Top\n\np\n\n### Before\n\nb\n\n---\n\n### Sub\n\nq\n\n---\n\n## Next\n\nr\n";
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), src.into(), None, text_style(), "test", 100, Default::default(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();

        let (child_axis_x, b_bounds) = vcx.update(|_, cx| {
            ed.update(cx, |e, _| {
                let rails = electron_visible_geoms(e).4;
                let axis = f32::from(rails[1].hit.axis_x);
                let b = e.painted.get(&TextPath::top(3)).expect("child paragraph is painted").0;
                (axis, b)
            })
        });
        let probe = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|w, _| {
                let sf = w.scale_factor();
                let mut has_child_line = false;
                let mut has_child_corner = false;
                for q in w.painted_quads() {
                    let qx = q.bounds.origin.x.as_f32() / sf;
                    let qy = q.bounds.origin.y.as_f32() / sf;
                    let qw = q.bounds.size.width.as_f32() / sf;
                    let qh = q.bounds.size.height.as_f32() / sf;
                    if (qx - (child_axis_x - 0.5)).abs() <= 1.0 {
                        if (qw - 1.0).abs() <= 0.6
                            && qh > 8.0
                            && qy < f32::from(b_bounds.bottom())
                            && qy + qh > f32::from(b_bounds.top())
                        {
                            has_child_line = true;
                        }
                        if (q.corner_radii.bottom_left.as_f32() / sf - RAIL_BEND).abs() <= 0.6
                            && q.border_widths.left.as_f32() > 0.0
                            && q.border_widths.bottom.as_f32() > 0.0
                        {
                            has_child_corner = true;
                        }
                    }
                }
                (has_child_line, has_child_corner)
            })
        };

        vcx.update(|_, cx| ed.update(cx, |e, cx| e.toggle_section(0, cx)));
        vcx.run_until_parked();
        assert!(vcx.update(|_, _| motion::fold_has_active(ed.entity_id())));
        assert_eq!(probe(vcx), (true, true), "collapsing parent clip draws child rail and corner");

        let mut frames = 0;
        while vcx.update(|_, _| motion::fold_has_active(ed.entity_id())) {
            assert!(frames < 400, "the fold did not end");
            frames += 1;
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }

        vcx.update(|_, cx| ed.update(cx, |e, cx| e.toggle_section(0, cx)));
        vcx.run_until_parked();
        let mut saw_line = false;
        let mut saw_corner = false;
        frames = 0;
        while vcx.update(|_, _| motion::fold_has_active(ed.entity_id())) {
            assert!(frames < 400, "the unfold did not end");
            frames += 1;
            let (l, c) = probe(vcx);
            saw_line |= l;
            saw_corner |= c;
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }
        assert!(saw_line && saw_corner, "unfolding parent clip draws child rail and corner");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn fold_all_and_unfold_all_move_only_outermost_and_keep_child_open_while_folding() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Note.md".into(), NESTED_BREAK.into(), None, text_style(), "test", 100, Default::default(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(900.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Read, w, cx)));
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.painted.clear();
                assert!(e.fold_level(Level::CollapseAll, cx));
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(
                motion::fold_animating_sections(ed.entity_id()),
                set(&["top", "next"]),
                "only outermost sections move on fold all"
            );
            ed.update(cx, |e, _| {
                assert!(e.painted.contains_key(&TextPath::top(3)), "child paragraph b stays visible on frame 1");
                assert!(e.painted.contains_key(&TextPath::top(5)), "child paragraph q stays visible on frame 1");
                assert!(
                    electron_visible_geoms(e).4[0].rule_join.is_some(),
                    "outer closing corner stays visible on frame 1"
                );
            });
        });
        let mut frames = 0;
        while vcx.update(|_, _| motion::fold_has_active(ed.entity_id())) {
            assert!(frames < 400, "fold all did not end");
            frames += 1;
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert_eq!(e.modes.folds.folded, set(&["top", "before", "sub", "next"]));
            assert!(e.modes.folds.clip_folded.is_empty());
        });

        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.painted.clear();
                script_fold(e, false, "", cx).unwrap();
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, _| motion::fold_animating_sections(ed.entity_id())),
            set(&["top", "next"]),
            "only outermost sections move on unfold all"
        );
        let mut saw_b = false;
        let mut saw_q = false;
        frames = 0;
        while vcx.update(|_, _| motion::fold_has_active(ed.entity_id())) {
            assert!(frames < 400, "unfold all did not end");
            frames += 1;
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                saw_b |= e.painted.contains_key(&TextPath::top(3));
                saw_q |= e.painted.contains_key(&TextPath::top(5));
            });
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }
        assert!(saw_b && saw_q, "child paragraphs appear while parent unfolds");
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.modes.folds.folded.is_empty());
            assert!(e.modes.folds.clip_folded.is_empty());
        });
    }

    #[test]
    fn no_headings_no_sections() {
        let m = Sections::build(&[], 3, |_| true);
        assert!(m.list.is_empty());
        assert_eq!(m.level_state(&HashSet::new()), (false, false));
    }

    #[test]
    fn column_x_centres_in_wide_and_shifted_viewports_and_clamps_narrow() {
        let wide = Bounds::new(point(px(0.0), px(0.0)), size(px(1100.0), px(800.0)));
        assert_eq!(compute_column_x(wide, px(680.0), 24.0), (px(210.0), px(890.0)));

        let shifted = Bounds::new(point(px(260.0), px(0.0)), size(px(840.0), px(800.0)));
        assert_eq!(compute_column_x(shifted, px(680.0), 24.0), (px(340.0), px(1020.0)));

        let narrow = Bounds::new(point(px(0.0), px(0.0)), size(px(500.0), px(800.0)));
        assert_eq!(compute_column_x(narrow, px(680.0), 24.0), (px(24.0), px(476.0)));
    }

    #[test]
    fn last_visible_in_section_skips_hidden_defs_and_anchors() {
        let m = Sections::build(&heads(&[(0, 2), (5, 2)]), 7, |_| true);
        // Blocks 3 and 4 are hidden (footnote defs / anchors / folded).
        assert_eq!(last_visible_in_section(&m.list[0], |b| b < 3), 2);
        // Empty open section falls back to its heading.
        assert_eq!(last_visible_in_section(&m.list[0], |b| b == 0), 0);
    }

    #[test]
    fn hit_section_matches_electron_dom_regions_and_respects_occlusion() {
        // Outer section: col_left=210..890, axis=197, sec_top=100..524, tall H1 marker at y=119.
        let outer = RailHit {
            section: 0,
            axis_x: px(197.0),
            marker_rect: Some(Bounds::new(point(px(185.0), px(107.0)), size(px(24.0), px(24.0)))),
            rail_rect: Bounds::new(point(px(185.0), px(100.0)), size(px(24.0), px(424.0))),
            body_rect: Bounds::new(point(px(210.0), px(100.0)), size(px(680.0), px(424.0))),
        };
        // Inner section: indent=18, axis=215, sec_top=220..474, small H5 marker at y=229 (extends 3px above sec_top).
        let inner = RailHit {
            section: 1,
            axis_x: px(215.0),
            marker_rect: Some(Bounds::new(point(px(203.0), px(217.0)), size(px(24.0), px(24.0)))),
            rail_rect: Bounds::new(point(px(203.0), px(220.0)), size(px(24.0), px(254.0))),
            body_rect: Bounds::new(point(px(210.0), px(220.0)), size(px(680.0), px(254.0))),
        };
        // Sibling top-level section after a 26px margin gap: sec_top=550..700.
        let next = RailHit {
            section: 2,
            axis_x: px(197.0),
            marker_rect: Some(Bounds::new(point(px(185.0), px(553.0)), size(px(24.0), px(24.0)))),
            rail_rect: Bounds::new(point(px(185.0), px(550.0)), size(px(24.0), px(150.0))),
            body_rect: Bounds::new(point(px(210.0), px(550.0)), size(px(680.0), px(150.0))),
        };
        let rails = [outer, inner, next];

        // Occluded or outside viewport -> None.
        assert_eq!(hit_section(point(px(197.0), px(250.0)), &rails, false), None);
        // Outer left margin and right margin -> None.
        assert_eq!(hit_section(point(px(184.5), px(250.0)), &rails, true), None);
        assert_eq!(hit_section(point(px(890.5), px(250.0)), &rails, true), None);
        // Rail strip above tall H1 marker ([100, 107]) -> Some(0), no top dead zone.
        assert_eq!(hit_section(point(px(197.0), px(102.0)), &rails, true), Some(0));
        // Outer rail gutter (even beside inner section) hits outer section.
        assert_eq!(hit_section(point(px(197.0), px(250.0)), &rails, true), Some(0));
        // Overlap zone [203, 209] belongs to inner section (child in DOM order).
        assert_eq!(hit_section(point(px(204.0), px(250.0)), &rails, true), Some(1));
        assert_eq!(hit_section(point(px(208.0), px(250.0)), &rails, true), Some(1));
        // Small-heading marker extending above sec_top ([217, 220]) hits inner section.
        assert_eq!(hit_section(point(px(215.0), px(218.5)), &rails, true), Some(1));
        // Nested padding-left: 18px strip [210, 228], including [227, 228], hits inner (no 1px slit).
        assert_eq!(hit_section(point(px(227.5), px(250.0)), &rails, true), Some(1));
        // Gap above nested heading ([200, 220]) belongs to outer section.
        assert_eq!(hit_section(point(px(400.0), px(210.0)), &rails, true), Some(0));
        // Inner body vs outer body.
        assert_eq!(hit_section(point(px(400.0), px(250.0)), &rails, true), Some(1));
        assert_eq!(hit_section(point(px(400.0), px(150.0)), &rails, true), Some(0));
        // Margin gap between top-level siblings ([524, 550]) -> None.
        assert_eq!(hit_section(point(px(197.0), px(535.0)), &rails, true), None);
        assert_eq!(hit_section(point(px(400.0), px(535.0)), &rails, true), None);
        // Next top-level section -> Some(2).
        assert_eq!(hit_section(point(px(400.0), px(580.0)), &rails, true), Some(2));
    }

    #[test]
    fn fallback_head0_extra_accounts_for_breadcrumb_bar() {
        let inset = px(32.0);
        assert_eq!(fallback_head0_extra(inset, false), inset);
        let with_bar = fallback_head0_extra(inset, true);
        assert!(with_bar > inset);
        assert_eq!(with_bar, inset + px(Editor::breadcrumb_bar_height()));
    }

    #[test]
    fn section_chain_includes_heading_own_section_for_navigation_reveal() {
        let m = sample();
        assert_eq!(m.chain(2), vec![0]);
        assert_eq!(m.chain(4), vec![1, 0]);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn fold_motion_budgets_code_at_its_drawn_height() {
        struct MotionClipHost {
            ed: Entity<Editor>,
            frame: Option<motion::FoldFrame>,
        }

        impl gpui::Render for MotionClipHost {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let Some(frame) = self.frame else {
                    return div().into_any_element();
                };
                let key = self
                    .ed
                    .read(cx)
                    .modes
                    .folds
                    .map
                    .as_ref()
                    .and_then(|(_, m)| m.list.first())
                    .map(|s| s.key.clone())
                    .unwrap_or_default();
                SectionFoldMotionElement {
                    ed: self.ed.clone(),
                    sec_ix: 0,
                    head: 0,
                    key,
                    frame,
                }
                .into_any_element()
            }
        }

        let code: String = (1..=100).map(|i| format!("let line_{i:03} = {i};\n")).collect();
        let src = format!("## Section\n\n```text\n{code}```\n\nAfter folded code.\n");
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
        let mut cx = gpui::TestAppContext::single();
        let (host, vcx) = cx.add_window_view(move |_, cx| {
            let ed = cx.new(|cx| {
                Editor::from_text(
                    std::path::PathBuf::from("FoldCode.md"),
                    src,
                    None,
                    style,
                    "test",
                    100,
                    std::path::PathBuf::new(),
                    cx,
                )
            });
            MotionClipHost { ed, frame: None }
        });
        let ed = vcx.update(|_, cx| host.read(cx).ed.clone());
        vcx.update(|window, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Read, window, cx);
                e.viewport_h = 700.0;
                let _ = e.sections();
                assert!(!e.editable);
            });
        });

        // Case 1: expand animation frame after measuring (need_measure = false).
        vcx.update(|_, cx| {
            ed.update(cx, |e, _| e.painted.clear());
            host.update(cx, |h, cx| {
                h.frame = Some(motion::FoldFrame {
                    target_expanded: true,
                    cur_h: 450.0,
                    cur_opacity: 1.0,
                    raw_t: 0.5,
                    start_opacity: 1.0,
                    need_measure: false,
                    viewport_h: 700.0,
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(
                ed.read(cx).painted.contains_key(&TextPath::top(2)),
                "paragraph after folded code must be painted during expand animation"
            );
        });

        // Case 2: collapse animation frame (need_measure = false).
        vcx.update(|_, cx| {
            ed.update(cx, |e, _| e.painted.clear());
            host.update(cx, |h, cx| {
                h.frame = Some(motion::FoldFrame {
                    target_expanded: false,
                    cur_h: 450.0,
                    cur_opacity: 1.0,
                    raw_t: 0.5,
                    start_opacity: 1.0,
                    need_measure: false,
                    viewport_h: 700.0,
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(
                ed.read(cx).painted.contains_key(&TextPath::top(2)),
                "paragraph after folded code must be painted during collapse animation"
            );
        });

        // Case 3: manually unfolded code block on measuring frame (need_measure = true).
        vcx.update(|_, cx| {
            ed.update(cx, |e, _| {
                e.set_code_open(&TextPath::top(1), true);
                e.painted.clear();
            });
            host.update(cx, |h, cx| {
                h.frame = Some(motion::FoldFrame {
                    target_expanded: true,
                    cur_h: 450.0,
                    cur_opacity: 1.0,
                    raw_t: 0.0,
                    start_opacity: 1.0,
                    need_measure: true,
                    viewport_h: 700.0,
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(
                !ed.read(cx).painted.contains_key(&TextPath::top(2)),
                "unfolded long code block should exhaust the measuring frame budget before block 2"
            );
        });
    }

}

fn fallback_head0_extra(note_top_inset: Pixels, has_bc_bar: bool) -> Pixels {
    note_top_inset
        + if has_bc_bar {
            px(Editor::breadcrumb_bar_height())
        } else {
            px(0.0)
        }
}
