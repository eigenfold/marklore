//! Shared hierarchy list (`HierarchyList`) and row chrome for tree-like lists:
//! move-folder chooser (`treedialogs/`), folder index (`indexview/`),
//! start-page library contents (`startcontents.rs`), export plan/picker
//! (`export_dialog/`), document heading outline (`outline.rs`), and library
//! search results (`libsearch.rs`), and the library sidebar (`tree.rs`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
#[cfg(feature = "shot")]
use std::rc::Rc;
#[cfg(feature = "shot")]
use std::sync::atomic::{AtomicU8, Ordering};

use gpui::prelude::*;
#[cfg(feature = "shot")]
use gpui::{Bounds, canvas};
use gpui::{
    AnyElement, App, Div, EntityId, Font, FontWeight, Hsla, ListAlignment, ListOffset, ListState,
    MouseButton, Pixels, ScrollHandle, ScrollStrategy, SharedString, Stateful,
    UniformListScrollHandle, Window, div, point, px, uniform_list,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::icons::{self, Icon};
use crate::motion::{self, FoldClip, FoldKey};
use crate::scrollbar::{self, Scrollbar};
use crate::shell_style::{index_page as ix_css, radius, space, tabular_nums, typography, ui_font};
use crate::theme::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disclosure {
    None,
    Closed,
    Open,
}

impl Disclosure {
    pub(crate) fn from_state(expandable: bool, closed: bool) -> Self {
        match (expandable, closed) {
            (false, _) => Self::None,
            (true, true) => Self::Closed,
            (true, false) => Self::Open,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowRole {
    Item,
    Group,
    Header { navigable: bool },
    Prose { block_ix: usize },
    InlineInput,
    Passive,
}

impl RowRole {
    pub(crate) fn is_navigable(self) -> bool {
        matches!(self, Self::Item | Self::Group | Self::Header { navigable: true })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HierarchyRow {
    pub id: String,
    pub splice_key: String,
    pub depth: usize,
    pub parent: Option<usize>,
    pub disclosure: Disclosure,
    pub fold_key: Option<String>,
    pub role: RowRole,
}

impl HierarchyRow {
    pub(crate) fn flat(id: impl Into<String>) -> Self {
        let id = id.into();
        Self::node(id.clone(), id, 0, Disclosure::None, None, RowRole::Item)
    }

    pub(crate) fn node(
        id: impl Into<String>,
        splice_key: impl Into<String>,
        depth: usize,
        disclosure: Disclosure,
        fold_key: Option<String>,
        role: RowRole,
    ) -> Self {
        Self { id: id.into(), splice_key: splice_key.into(), depth, parent: None, disclosure, fold_key, role }
    }

    pub(crate) fn meta(id: impl Into<String>, splice_key: impl Into<String>, depth: usize, role: RowRole) -> Self {
        Self::node(id, splice_key, depth, Disclosure::None, None, role)
    }

    pub(crate) fn with_parent(mut self, parent: Option<usize>) -> Self {
        self.parent = parent;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepEdge {
    Edge(ListEdge),
    ExitStart,
}

impl From<ListEdge> for StepEdge {
    fn from(edge: ListEdge) -> Self {
        Self::Edge(edge)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerticalStep {
    Row(usize),
    Prose { block_ix: usize, from_top: bool },
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HorizontalStep {
    Open(usize),
    Close(usize),
    Focus(usize),
    Prose { block_ix: usize, from_top: bool },
    None,
}

#[derive(Clone, Default)]
enum HierarchyBacking {
    #[default]
    Detached,
    Fixed(ScrollHandle),
    Uniform(UniformListScrollHandle),
    Variable(ListState),
}

#[derive(Clone, Default)]
pub(crate) struct HierarchyList {
    rows: Vec<HierarchyRow>,
    backing: HierarchyBacking,
}

impl HierarchyList {
    pub(crate) fn from_rows(mut rows: Vec<HierarchyRow>) -> Self {
        let mut anc_stack: Vec<(usize, usize)> = Vec::new();
        for i in 0..rows.len() {
            match rows[i].role {
                RowRole::Passive | RowRole::Prose { .. } | RowRole::Header { .. } => anc_stack.clear(),
                _ => {
                    let d = rows[i].depth;
                    while anc_stack.last().is_some_and(|&(ad, _)| ad >= d) {
                        anc_stack.pop();
                    }
                    if rows[i].parent.is_none() {
                        rows[i].parent = anc_stack.last().map(|&(_, idx)| idx);
                    }
                    if rows[i].fold_key.is_some() {
                        anc_stack.push((d, i));
                    }
                }
            }
        }
        Self { rows, backing: HierarchyBacking::Detached }
    }

    pub(crate) fn fixed(scroll: ScrollHandle, rows: Vec<HierarchyRow>) -> Self {
        Self { backing: HierarchyBacking::Fixed(scroll), ..Self::from_rows(rows) }
    }

    pub(crate) fn uniform(scroll: UniformListScrollHandle, rows: Vec<HierarchyRow>) -> Self {
        Self { backing: HierarchyBacking::Uniform(scroll), ..Self::from_rows(rows) }
    }

    /// Walk a preorder listing. A closed row reports how many following
    /// entries it hides, also used for its count badge.
    pub(crate) fn visible_rows<T>(
        rows: &[T],
        hidden_count: impl Fn(usize, &T) -> Option<usize>,
    ) -> impl Iterator<Item = (usize, &T, Option<usize>)> {
        let mut next = 0;
        std::iter::from_fn(move || {
            let ix = next;
            let row = rows.get(ix)?;
            let hidden = hidden_count(ix, row);
            next += 1 + hidden.unwrap_or(0);
            Some((ix, row, hidden))
        })
    }

    pub(crate) fn row(&self, ix: usize) -> Option<&HierarchyRow> {
        self.rows.get(ix)
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn row_indent_px(&self, ix: usize, base: f32, step: f32, max_depth: Option<usize>) -> f32 {
        self.row_indent_steps_px(ix, base, step, step, max_depth)
    }

    pub(crate) fn row_indent_steps_px(&self, ix: usize, base: f32, first_step: f32, step: f32, max_depth: Option<usize>) -> f32 {
        match self.row(ix).map_or(0, |r| max_depth.map_or(r.depth, |m| r.depth.min(m))) {
            0 => base,
            d => base + first_step + ((d - 1) as f32) * step,
        }
    }

    pub(crate) fn index_of_id(&self, id: &str) -> Option<usize> {
        (!id.is_empty()).then(|| self.rows.iter().position(|r| r.id == id)).flatten()
    }

    fn ancestors(&self, ix: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.row(ix).and_then(|r| r.parent), |&p| self.rows[p].parent)
    }

    fn is_descendant_of(&self, ix: usize, ancestor_ix: usize) -> bool {
        self.ancestors(ix).take_while(|&p| p >= ancestor_ix).any(|p| p == ancestor_ix)
    }

    pub(crate) fn descendant_range(&self, anchor_ix: usize) -> Range<usize> {
        let start = (anchor_ix + 1).min(self.rows.len());
        let mut end = start;
        while end < self.rows.len() && self.is_descendant_of(end, anchor_ix) {
            end += 1;
        }
        start..end
    }

    pub(crate) fn descendant_range_by_fold_key(&self, key: &str) -> Option<(usize, Range<usize>)> {
        let anchor_ix = self.rows.iter().position(|r| r.fold_key.as_deref() == Some(key))?;
        Some((anchor_ix, self.descendant_range(anchor_ix)))
    }

    pub(crate) fn first_child_index(&self, ix: usize) -> Option<usize> {
        (self.row(ix)?.disclosure == Disclosure::Open).then(|| {
            self.descendant_range(ix)
                .find(|&j| self.rows[j].parent == Some(ix) && self.rows[j].role.is_navigable())
        })?
    }

    pub(crate) fn ancestor_rails(&self, ix: usize) -> Vec<(usize, String)> {
        let mut out: Vec<_> = self
            .ancestors(ix)
            .filter_map(|a| Some((self.rows[a].depth, self.rows[a].fold_key.clone()?)))
            .collect();
        out.reverse();
        out
    }

    pub(crate) fn has_ancestor_fold_key(&self, ix: usize, keys: &HashSet<&str>) -> bool {
        self.ancestors(ix)
            .any(|a| self.rows[a].fold_key.as_deref().is_some_and(|fk| keys.contains(fk)))
    }

    pub(crate) fn step_cursor(&self, current: Option<usize>, step: ListStep, edge: impl Into<StepEdge>) -> Option<usize> {
        let nav = |i: usize| self.rows[i].role.is_navigable();
        match (edge.into(), step) {
            (StepEdge::Edge(e), _) => step_list_cursor(current, step, self.rows.len(), nav, e),
            (StepEdge::ExitStart, ListStep::By(d)) if d != 0 => {
                let ix: Vec<usize> = (0..self.rows.len()).filter(|&i| nav(i)).collect();
                let r = current.map(|c| ix.partition_point(|&i| i < c.min(self.rows.len().saturating_sub(1))));
                if d > 0 && r.is_some_and(|r| ix.get(r) != current.as_ref()) {
                    return r.and_then(|r| ix.get(r)).or(ix.last()).copied();
                }
                crate::find::search_field::step_results_or_field(r, d > 0, ix.len()).map(|k| ix[k])
            }
            (StepEdge::ExitStart, _) => step_list_cursor(current, step, self.rows.len(), nav, ListEdge::Clamp),
        }
    }

    pub(crate) fn reveal_index(&self, ix: usize) {
        if ix >= self.rows.len() {
            return;
        }
        match &self.backing {
            HierarchyBacking::Detached => {}
            HierarchyBacking::Fixed(scroll) => scroll.scroll_to_item(ix),
            HierarchyBacking::Uniform(scroll) => scroll.scroll_to_item(ix, ScrollStrategy::Nearest),
            HierarchyBacking::Variable(list) => list.scroll_to_reveal_item(ix),
        }
    }

    pub(crate) fn scroll_to_top(&self) {
        match &self.backing {
            HierarchyBacking::Fixed(scroll) => scroll.set_offset(point(px(0.0), px(0.0))),
            HierarchyBacking::Uniform(scroll) if !self.rows.is_empty() => scroll.scroll_to_item(0, ScrollStrategy::Top),
            _ => {}
        }
    }

    pub(crate) fn reveal_id(&self, id: &str) {
        if let Some(ix) = self.index_of_id(id) {
            self.reveal_index(ix);
        }
    }

    pub(crate) fn step_and_reveal(&self, current: Option<usize>, step: ListStep, edge: impl Into<StepEdge>) -> Option<usize> {
        let next = self.step_cursor(current, step, edge)?;
        self.reveal_index(next);
        Some(next)
    }

    fn scan_from<'a, T>(&'a self, from_ix: usize, forward: bool, f: impl Fn(usize, &'a HierarchyRow) -> Option<Option<T>>) -> Option<T> {
        if forward {
            ((from_ix + 1)..self.rows.len()).find_map(|i| f(i, &self.rows[i]))?
        } else {
            (0..from_ix).rev().find_map(|i| f(i, &self.rows[i]))?
        }
    }

    pub(crate) fn enter_from_prose(&self, from_ix: usize, forward: bool) -> Option<(usize, &str)> {
        self.scan_from(from_ix, forward, |i, r| match r.role {
            RowRole::Prose { .. } => Some(None),
            role if role.is_navigable() => Some(Some((i, r.id.as_str()))),
            _ => None,
        })
    }

    fn adjacent_prose(&self, from_ix: usize, forward: bool) -> Option<usize> {
        self.scan_from(from_ix, forward, |_, r| match r.role {
            RowRole::Prose { block_ix } => Some(Some(block_ix)),
            role if !matches!(role, RowRole::Header { .. }) && role.is_navigable() => Some(None),
            _ => None,
        })
    }

    pub(crate) fn step_vertical_with_prose(
        &self,
        current_ix: Option<usize>,
        delta: isize,
        stop_at_prose: bool,
    ) -> VerticalStep {
        let Some(pos) = current_ix else {
            return self.step_cursor(None, ListStep::By(delta), ListEdge::Clamp).map_or(VerticalStep::None, VerticalStep::Row);
        };
        let dir = delta.signum();
        if dir == 0 {
            return VerticalStep::None;
        }
        let next_nav = self.step_cursor(Some(pos), ListStep::By(dir), ListEdge::Clamp);
        if stop_at_prose {
            let prose_of = |r: &HierarchyRow| match r.role {
                RowRole::Prose { block_ix } => Some(block_ix),
                _ => None,
            };
            let hit = if dir > 0 {
                let end = next_nav.filter(|&n| n > pos).unwrap_or(self.rows.len());
                self.rows[(pos + 1).min(end)..end].iter().find_map(prose_of)
            } else {
                let start = next_nav.filter(|&n| n < pos).map_or(0, |n| n + 1);
                self.rows[start..pos.max(start)].iter().rev().find_map(prose_of)
            };
            if let Some(block_ix) = hit {
                return VerticalStep::Prose { block_ix, from_top: dir > 0 };
            }
        }
        next_nav.filter(|&ni| ni != pos).map_or(VerticalStep::None, VerticalStep::Row)
    }

    pub(crate) fn step_horizontal(&self, ix: usize, right: bool, allow_prose: bool) -> HorizontalStep {
        self.step_horizontal_with(ix, right, allow_prose, || self.first_child_index(ix))
    }

    pub(crate) fn step_horizontal_with(
        &self, ix: usize, right: bool, allow_prose: bool, first_child: impl FnOnce() -> Option<usize>,
    ) -> HorizontalStep {
        let Some(row) = self.row(ix) else { return HorizontalStep::None };
        let prose_step = |fwd| {
            self.adjacent_prose(ix, fwd)
                .map_or(HorizontalStep::None, |block_ix| HorizontalStep::Prose { block_ix, from_top: fwd })
        };
        if right {
            match row.disclosure {
                Disclosure::Closed => HorizontalStep::Open(ix),
                Disclosure::Open => first_child().map_or(HorizontalStep::None, HorizontalStep::Focus),
                Disclosure::None if allow_prose => prose_step(true),
                Disclosure::None => HorizontalStep::None,
            }
        } else {
            match row.disclosure {
                Disclosure::Open => HorizontalStep::Close(ix),
                Disclosure::Closed | Disclosure::None => match row.parent {
                    Some(p) => HorizontalStep::Focus(p),
                    None if allow_prose => prose_step(false),
                    None => HorizontalStep::None,
                },
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_variable_list(
        &mut self,
        list: &mut ListState,
        scrollbar: Option<&Scrollbar>,
        next_rows: Vec<HierarchyRow>,
        make_hints: impl FnOnce() -> Vec<Pixels>,
        can_splice: bool,
        restored_top: Option<ListOffset>,
        fold_anchors: &[usize],
    ) -> bool {
        let prev = std::mem::replace(&mut self.rows, Self::from_rows(next_rows).rows);
        let total = self.rows.len();
        let rebuilt = if can_splice {
            let mut lo = 0;
            while lo < prev.len() && lo < total && prev[lo].splice_key == self.rows[lo].splice_key {
                lo += 1;
            }
            let (mut old_hi, mut new_hi) = (prev.len(), total);
            while old_hi > lo && new_hi > lo && prev[old_hi - 1].splice_key == self.rows[new_hi - 1].splice_key {
                old_hi -= 1;
                new_hi -= 1;
            }
            if lo < old_hi || lo < new_hi {
                if let Some(sb) = scrollbar {
                    sb.cancel(list);
                }
                list.splice(lo..old_hi, new_hi - lo);
                scrollbar::set_item_height_hints(list, make_hints());
                let (rm_lo, rm_hi) = (lo.saturating_sub(1), new_hi.max(lo).min(total));
                if rm_lo < rm_hi {
                    list.remeasure_items(rm_lo..rm_hi);
                }
            }
            for &a in fold_anchors.iter().filter(|&&a| a < total) {
                list.remeasure_items(a..(a + 1));
            }
            false
        } else {
            if let Some(sb) = scrollbar {
                sb.cancel(list);
            }
            *list = scrollbar::with_item_height_hints(
                ListState::new(total, ListAlignment::Top, px(scrollbar::OVERDRAW)).measure_in_idle_frames(),
                make_hints(),
            );
            if let Some(mut top) = restored_top
                && total > 0
                && (top.item_ix > 0 || f32::from(top.offset_in_item) > 0.0)
            {
                if top.item_ix >= total {
                    top = ListOffset { item_ix: total - 1, offset_in_item: px(0.0) };
                }
                list.scroll_to(top);
            }
            true
        };
        self.backing = HierarchyBacking::Variable(list.clone());
        rebuilt
    }

    pub(crate) fn mount_fixed(
        &self,
        el: Stateful<Div>,
        smooth_id: &'static str,
        mut render_row: impl FnMut(usize, &HierarchyRow) -> AnyElement,
        tail: impl IntoIterator<Item = AnyElement>,
    ) -> Stateful<Div> {
        let scroll = match &self.backing {
            HierarchyBacking::Fixed(s) => s.clone(),
            _ => ScrollHandle::new(),
        };
        el.overflow_y_scroll()
            .track_scroll(&scroll)
            .children(self.rows.iter().enumerate().map(|(ix, row)| render_row(ix, row)))
            .children(tail)
            .child(crate::smooth_scroll::wheel_for_handle(smooth_id, scroll, None))
    }

    pub(crate) fn render_fixed_well(
        &self,
        id: &'static str,
        smooth_id: &'static str,
        height: f32,
        p: &Palette,
        empty: impl FnOnce() -> AnyElement,
        mut render_row: impl FnMut(usize, &HierarchyRow) -> AnyElement,
    ) -> AnyElement {
        let well = div().id(id).w_full().h(px(height)).p(px(space::S1)).rounded(px(radius::MD)).bg(p.panel).flex().flex_col();
        self.mount_fixed(
            well,
            smooth_id,
            |ix, row| {
                let body = render_row(ix, row);
                if row.depth == 0 { body } else { div().w_full().pl(px(indent_px(row.depth, 1.0))).child(body).into_any_element() }
            },
            self.rows.is_empty().then(empty),
        )
        .into_any_element()
    }

    pub(crate) fn mount_uniform<E: ParentElement>(
        &self,
        el: E,
        id: &'static str,
        smooth_id: &'static str,
        on_scroll: Option<crate::smooth_scroll::OnScrollHook>,
        render_rows: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
    ) -> E {
        let (list, base) = self.uniform_element(id, render_rows);
        el.child(list.size_full())
            .child(crate::smooth_scroll::wheel_for_handle(smooth_id, base, on_scroll))
    }

    pub(crate) fn uniform_element(
        &self,
        id: &'static str,
        render_rows: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
    ) -> (gpui::UniformList, ScrollHandle) {
        let scroll = match &self.backing {
            HierarchyBacking::Uniform(s) => s.clone(),
            _ => UniformListScrollHandle::new(),
        };
        let base = scroll.0.borrow().base_handle.clone();
        (uniform_list(id, self.len(), render_rows).track_scroll(&scroll), base)
    }
}

pub(crate) fn indent_px(depth: usize, zoom: f32) -> f32 {
    (depth as f32) * (ix_css::INDENT_STEP * zoom)
}

pub(crate) fn cancel_fold_clip<T>(fold_clips: &mut HashMap<FoldKey, Vec<T>>, owner: EntityId, key: &FoldKey) {
    fold_clips.remove(key);
    motion::fold_cancel(owner, key);
}

#[derive(Clone, Copy)]
pub(crate) struct FoldMotionCtx {
    pub owner: EntityId,
    pub rev: u64,
    pub mode: u8,
    pub viewport_h: f32,
    pub animate: bool,
}

impl FoldMotionCtx {
    pub(crate) fn start<T>(
        self,
        clips: &mut HashMap<FoldKey, Vec<T>>,
        key: FoldKey,
        anchor: usize,
        desc: Vec<T>,
        open_h: Option<f32>,
        expand: bool,
    ) -> bool {
        if !self.animate || desc.is_empty() || open_h.is_some_and(|h| h <= 0.5) {
            cancel_fold_clip(clips, self.owner, &key);
            return false;
        }
        if open_h.is_none() {
            motion::fold_clear_open_height(self.owner, &key);
        }
        clips.insert(key.clone(), desc);
        motion::fold_set_anchor(self.owner, anchor);
        self.run(clips, key, anchor, open_h, expand)
    }

    pub(crate) fn reverse<T>(self, clips: &mut HashMap<FoldKey, Vec<T>>, key: FoldKey, anchor: usize, expand: bool) -> bool {
        self.run(clips, key, anchor, None, expand)
    }

    pub(crate) fn finish_toggle<T>(
        self,
        clips: &mut HashMap<FoldKey, Vec<T>>,
        key: FoldKey,
        already_animating: bool,
        anchor: usize,
        collapse_snap: Option<(usize, Vec<T>, Option<f32>)>,
        next_closed: bool,
    ) {
        if already_animating {
            self.reverse(clips, key, anchor, !next_closed);
        } else if let Some((snap_anchor, desc, open_h)) = collapse_snap {
            self.start(clips, key, snap_anchor, desc, open_h, false);
        } else if !self.animate {
            cancel_fold_clip(clips, self.owner, &key);
        }
    }

    fn run<T>(self, clips: &mut HashMap<FoldKey, Vec<T>>, key: FoldKey, anchor: usize, open_h: Option<f32>, expand: bool) -> bool {
        let ok = self.animate
            && motion::fold_start(
                self.owner, self.rev, self.mode, key.clone(), expand, anchor, anchor..(anchor + 1), 0.0, open_h, self.viewport_h, true,
            );
        if !ok {
            clips.remove(&key);
        }
        ok
    }
}

pub(crate) fn drain_fold_clips<T>(
    items: &mut Vec<T>,
    fold_clips: &mut HashMap<FoldKey, Vec<T>>,
    range_of: impl Fn(&[T], &FoldKey) -> Option<Range<usize>>,
) {
    let keys: Vec<FoldKey> = fold_clips.keys().cloned().collect();
    for key in keys {
        if let Some(r) = range_of(items, &key)
            && !r.is_empty()
        {
            fold_clips.insert(key, items.drain(r).collect());
        }
    }
}

pub(crate) fn render_fold_clip(
    owner: EntityId,
    key: FoldKey,
    child_count: usize,
    viewport_h: f32,
    row_step_h: impl Fn(usize) -> f32,
    mut render_child: impl FnMut(usize) -> AnyElement,
) -> Option<AnyElement> {
    let frame = motion::fold_state(owner, &key)?;
    let build = frame.need_measure || (frame.cur_h > 0.5 && frame.cur_opacity > 0.001);
    let content = if build && child_count > 0 {
        let max_b = viewport_h + ix_css::ROW_MIN_H * 2.0;
        let budget = if frame.need_measure { max_b } else { (frame.cur_h + ix_css::ROW_MIN_H * 2.0).min(max_b) };
        let (mut col, mut est_h) = (div().w_full().flex().flex_col(), 0.0f32);
        for i in 0..child_count {
            if est_h >= budget && i >= 1 {
                break;
            }
            col = col.child(render_child(i));
            est_h += row_step_h(i);
        }
        col.into_any_element()
    } else {
        div().w_full().into_any_element()
    };
    Some(FoldClip::new(owner, key, frame, content).into_any_element())
}

pub(crate) fn zoom_factor(zoom_pct: u16) -> f32 {
    (zoom_pct as f32 / 100.0).max(0.5)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Folder,
    Note,
    Missing,
    UnlistedGroup,
    Unlisted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowSurface {
    Start,
    Index,
}

#[cfg(feature = "shot")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RowFontVariant {
    IndexReading = 0,
    BothUi = 1,
    BothReading = 2,
}

#[cfg(feature = "shot")]
static ROW_FONT_VARIANT: AtomicU8 = AtomicU8::new(RowFontVariant::BothUi as u8);

#[cfg(feature = "shot")]
impl RowFontVariant {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a" | "index-reading" => Ok(Self::IndexReading),
            "b" | "both-ui" => Ok(Self::BothUi),
            "c" | "both-reading" => Ok(Self::BothReading),
            other => Err(format!("unknown list-font variant {other:?} (expected a|b|c)")),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::IndexReading => "a",
            Self::BothUi => "b",
            Self::BothReading => "c",
        }
    }

    pub(crate) const fn uses_reading_font(self, surface: RowSurface) -> bool {
        matches!(
            (self, surface),
            (Self::IndexReading, RowSurface::Index) | (Self::BothReading, _)
        )
    }
}

#[cfg(feature = "shot")]
pub(crate) fn set_row_font_variant(variant: RowFontVariant) {
    ROW_FONT_VARIANT.store(variant as u8, Ordering::Release);
}

#[cfg(feature = "shot")]
pub(crate) fn row_font_variant() -> RowFontVariant {
    match ROW_FONT_VARIANT.load(Ordering::Acquire) {
        0 => RowFontVariant::IndexReading,
        2 => RowFontVariant::BothReading,
        _ => RowFontVariant::BothUi,
    }
}

pub(crate) fn row_font(
    surface: RowSurface,
    kind: RowKind,
    reading_font: Option<&Font>,
    cx: &App,
) -> Font {
    if kind == RowKind::UnlistedGroup {
        return ui_font(cx);
    }
    #[cfg(feature = "shot")]
    {
        if row_font_variant().uses_reading_font(surface)
            && let Some(rf) = reading_font
        {
            return rf.clone();
        }
    }
    #[cfg(not(feature = "shot"))]
    let _ = (surface, reading_font);
    ui_font(cx)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowLook {
    pub size: f32,
    pub line_height: f32,
    pub weight: FontWeight,
    pub ink: Hsla,
}

pub(crate) fn row_look(kind: RowKind, zoom: f32, p: &Palette) -> RowLook {
    let (size, line_height, weight, ink) = match kind {
        RowKind::Folder => (ix_css::FOLDER_SIZE, ix_css::FOLDER_LH, FontWeight::SEMIBOLD, p.ink),
        RowKind::Note => (ix_css::NOTE_SIZE, ix_css::NOTE_LH, FontWeight::NORMAL, p.ink),
        RowKind::Missing => (ix_css::NOTE_SIZE, ix_css::NOTE_LH, FontWeight::NORMAL, p.danger),
        RowKind::UnlistedGroup => {
            let sm = typography::CHROME_SM;
            (sm.size, sm.line_height, FontWeight::NORMAL, p.muted)
        }
        RowKind::Unlisted => (ix_css::NOTE_SIZE, ix_css::NOTE_LH, FontWeight::NORMAL, p.muted),
    };
    RowLook {
        size: size * zoom,
        line_height: line_height * zoom,
        weight,
        ink,
    }
}

pub(crate) fn rail_axis_x_px(anc_depth: usize, zoom: f32) -> f32 {
    (anc_depth as f32) * (ix_css::INDENT_STEP * zoom) + (ix_css::INDENT_HALF * zoom)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_twisty(
    twisty_id: SharedString,
    arrow_id: SharedString,
    tw_grp: SharedString,
    expandable: bool,
    closed: bool,
    lit: bool,
    line_height: f32,
    align_first_line: bool,
    zoom: f32,
    p: &Palette,
    on_hover: impl Fn(bool, &mut Window, &mut App) + 'static,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    #[cfg(feature = "shot")] on_bounds: Option<Box<dyn Fn(Bounds<Pixels>)>>,
) -> AnyElement {
    let marker_col = if lit { p.ink } else { p.muted };
    let inner = if expandable {
        let hover_fg = p.ink;
        #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
        let mut tw = div()
            .id(twisty_id)
            .group(tw_grp.clone())
            .relative()
            .flex_none()
            .size(px(ix_css::TWISTY_W * zoom))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(motion::disclosure(arrow_id, !closed, move |_| {
                icons::icon(Icon::ChevronRight, icons::COMPACT_GLYPH * zoom, marker_col)
                    .group_hover(tw_grp, move |s| s.text_color(hover_fg))
            }))
            .on_hover(move |on, window, cx| on_hover(*on, window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            });
        #[cfg(feature = "shot")]
        if let Some(cb) = on_bounds {
            tw = tw.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| cb(bounds),
                )
                .absolute()
                .inset_0(),
            );
        }
        tw.into_any_element()
    } else {
        div()
            .flex_none()
            .w(px(ix_css::TWISTY_W * zoom))
            .h(px(ix_css::TWISTY_H * zoom))
            .into_any_element()
    };
    if align_first_line {
        div()
            .flex_none()
            .h(px(line_height))
            .flex()
            .items_center()
            .child(inner)
            .into_any_element()
    } else {
        inner
    }
}

pub(crate) fn render_folder_icon(line_height: f32, zoom: f32, p: &Palette) -> AnyElement {
    div()
        .flex_none()
        .h(px(line_height))
        .flex()
        .items_center()
        .child(icons::icon(Icon::Folder, ix_css::FOLDER_ICON * zoom, p.muted))
        .into_any_element()
}

pub(crate) fn render_title(
    id: SharedString,
    title: String,
    font: Font,
    look: &RowLook,
    allow_link_hover: bool,
    tip: Option<String>,
    p: &Palette,
) -> AnyElement {
    let accent = p.accent;
    div()
        .id(id)
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .font(font)
        .text_size(px(look.size))
        .line_height(px(look.line_height))
        .font_weight(look.weight)
        .text_color(look.ink)
        .when(allow_link_hover, |d| {
            d.cursor_pointer()
                .hover(move |s| s.text_color(accent).underline())
        })
        .when_some(tip, |d, tip| d.tooltip(crate::tooltip::Tooltip::text(tip)))
        .child(title)
        .into_any_element()
}

pub(crate) fn render_missing_tag(zoom: f32, p: &Palette, cx: &App) -> AnyElement {
    let xs = typography::CHROME_XS;
    div()
        .flex_none()
        .px(px(ix_css::TAG_PAD_X * zoom))
        .rounded(px(radius::SM))
        .bg(p.danger_soft)
        .font(ui_font(cx))
        .text_size(px(xs.size * zoom))
        .line_height(px(xs.line_height * zoom))
        .font_weight(FontWeight::NORMAL)
        .text_color(p.danger)
        .child(marklore_core::i18n::t("不存在"))
        .into_any_element()
}

pub(crate) fn render_count(
    count: usize,
    line_height: f32,
    align_first_line: bool,
    hide_on_group_hover: Option<(SharedString, bool)>,
    zoom: f32,
    p: &Palette,
    cx: &App,
) -> AnyElement {
    let sm = typography::CHROME_SM;
    let label = marklore_core::i18n::t_plural(count, "{n} 页", "{n} page", "{n} pages");
    let cnt = div()
        .flex_none()
        .pr(px(ix_css::COUNT_PAD_R * zoom))
        .font(ui_font(cx))
        .text_size(px(sm.size * zoom))
        .line_height(px(sm.line_height * zoom))
        .font_features(tabular_nums())
        .text_color(p.muted)
        .when_some(hide_on_group_hover, |d, (group_name, focused)| {
            d.group_hover(group_name, |s| s.opacity(0.0))
                .when(focused, |f| f.opacity(0.0))
        })
        .child(label);
    let wrap = div().flex_none().ml_auto();
    if align_first_line {
        wrap.h(px(line_height))
            .flex()
            .items_center()
            .child(cnt)
            .into_any_element()
    } else {
        wrap.child(cnt).into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_ancestor_rails(
    id_prefix: &str,
    row_id: &str,
    ancestor_rails: &[(usize, String)],
    hover_fold_key: Option<&str>,
    zoom: f32,
    p: &Palette,
    on_hover: impl Fn(String, bool, &mut Window, &mut App) + Clone + 'static,
    on_click: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    #[cfg(feature = "shot")] on_bounds: Option<Rc<dyn Fn(String, Bounds<Pixels>)>>,
) -> Vec<AnyElement> {
    let rail_offset = (ix_css::RAIL_HIT * zoom - ix_css::GUIDE_W) * 0.5;
    let mut rails = Vec::with_capacity(ancestor_rails.len());
    for (anc_depth, anc_key) in ancestor_rails {
        let axis_x = rail_axis_x_px(*anc_depth, zoom);
        let rail_lit = hover_fold_key == Some(anc_key.as_str());
        let rail_col = if rail_lit { p.accent } else { p.line };
        let fk = anc_key.clone();
        let fk_h = anc_key.clone();
        let hover_cb = on_hover.clone();
        let click_cb = on_click.clone();
        #[cfg_attr(not(feature = "shot"), allow(unused_mut))]
        let mut rail_el = div()
            .id(SharedString::from(format!("{id_prefix}:{row_id}:{anc_depth}")))
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(axis_x - rail_offset))
            .w(px(ix_css::RAIL_HIT * zoom))
            .cursor_pointer()
            .on_hover(move |on, window, cx| hover_cb(fk_h.clone(), *on, window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                click_cb(fk.clone(), window, cx);
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(rail_offset))
                    .w(px(ix_css::GUIDE_W))
                    .bg(rail_col),
            );
        #[cfg(feature = "shot")]
        if let Some(cb) = &on_bounds {
            let cb = cb.clone();
            let rkey = anc_key.clone();
            rail_el = rail_el.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| cb(rkey.clone(), bounds),
                )
                .absolute()
                .inset_0(),
            );
        }
        rails.push(rail_el.into_any_element());
    }
    rails
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn row_shell(
    row_id: SharedString,
    group_name: SharedString,
    align_start: bool,
    pad_y: f32,
    border_color: Hsla,
    bg_color: Option<Hsla>,
    clickable: bool,
    zoom: f32,
    p: &Palette,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = p.hover;
    div()
        .id(row_id)
        .group(group_name)
        .relative()
        .w_full()
        .min_h(px(ix_css::ROW_MIN_H * zoom))
        .pr(px(ix_css::ROW_PAD_R * zoom))
        .py(px(pad_y))
        .rounded(px(radius::SM))
        .border_1()
        .border_color(border_color)
        .when_some(bg_color, |d, bg| d.bg(bg))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .flex_row()
        .when(align_start, |d| d.items_start())
        .when(!align_start, |d| d.items_center())
        .gap(px(ix_css::ROW_GAP * zoom))
        .when(clickable, |d| d.cursor_pointer())
}

pub(crate) fn wrap_row_with_rails(
    row_el: AnyElement,
    rails: Vec<AnyElement>,
    depth: usize,
    top_pad: f32,
    max_w: Option<Pixels>,
    zoom: f32,
) -> AnyElement {
    let left_indent = indent_px(depth, zoom);
    div()
        .relative()
        .w_full()
        .when_some(max_w, |d, w| d.max_w(w))
        .when(top_pad > 0.0, |d| d.pt(px(top_pad)))
        .when(left_indent > 0.0, |d| d.pl(px(left_indent)))
        .child(row_el)
        .children(rails)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Theme, palette_for};

    #[test]
    fn row_look_decides_by_kind_without_level() {
        let p = palette_for(Theme::Light);
        let folder = row_look(RowKind::Folder, 1.0, &p);
        assert_eq!(
            (folder.size, folder.line_height, folder.weight, folder.ink),
            (15.0, 22.0, FontWeight::SEMIBOLD, p.ink)
        );

        let note = row_look(RowKind::Note, 1.0, &p);
        assert_eq!(
            (note.size, note.line_height, note.weight, note.ink),
            (14.0, 20.0, FontWeight::NORMAL, p.ink)
        );

        let miss = row_look(RowKind::Missing, 1.0, &p);
        assert_eq!(
            (miss.size, miss.line_height, miss.weight, miss.ink),
            (14.0, 20.0, FontWeight::NORMAL, p.danger)
        );

        let grp = row_look(RowKind::UnlistedGroup, 1.0, &p);
        assert_eq!(
            (grp.size, grp.line_height, grp.weight, grp.ink),
            (12.0, 16.0, FontWeight::NORMAL, p.muted)
        );

        let unlisted = row_look(RowKind::Unlisted, 1.0, &p);
        assert_eq!(
            (unlisted.size, unlisted.line_height, unlisted.weight, unlisted.ink),
            (14.0, 20.0, FontWeight::NORMAL, p.muted)
        );

        let folder_z = row_look(RowKind::Folder, 1.5, &p);
        assert_eq!((folder_z.size, folder_z.line_height), (22.5, 33.0));
        let note_z = row_look(RowKind::Note, 1.5, &p);
        assert_eq!((note_z.size, note_z.line_height), (21.0, 30.0));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn row_font_variant_switches_start_and_index_pages() {
        let a = RowFontVariant::parse("a").unwrap();
        let b = RowFontVariant::parse("both-ui").unwrap();
        let c = RowFontVariant::parse("C").unwrap();
        assert_eq!((a.as_str(), b.as_str(), c.as_str()), ("a", "b", "c"));
        assert!(RowFontVariant::parse("z").is_err());

        assert!(a.uses_reading_font(RowSurface::Index));
        assert!(!a.uses_reading_font(RowSurface::Start));
        assert!(!b.uses_reading_font(RowSurface::Index));
        assert!(!b.uses_reading_font(RowSurface::Start));
        assert!(c.uses_reading_font(RowSurface::Index));
        assert!(c.uses_reading_font(RowSurface::Start));
    }

    #[test]
    fn indent_and_rail_axis_align_under_parent_twisty() {
        assert_eq!(indent_px(0, 1.0), 0.0);
        assert_eq!(indent_px(1, 1.0), ix_css::INDENT_STEP);
        assert_eq!(rail_axis_x_px(0, 1.0), ix_css::INDENT_HALF);
        assert_eq!(rail_axis_x_px(1, 1.0), ix_css::INDENT_STEP + ix_css::INDENT_HALF);
    }

    #[test]
    fn hierarchy_list_traversal_rails_descendants_and_prose_steps() {
        let rows = vec![
            HierarchyRow::meta("", "prose:0", 0, RowRole::Prose { block_ix: 0 }),
            HierarchyRow::meta("header:0", "hdr:0", 0, RowRole::Header { navigable: false }),
            HierarchyRow::node("a", "a", 0, Disclosure::Open, Some("fk:a".into()), RowRole::Item),
            HierarchyRow::node("a1", "a1", 1, Disclosure::Open, Some("fk:a1".into()), RowRole::Item),
            HierarchyRow::meta("", "new:2", 2, RowRole::InlineInput),
            HierarchyRow::node("a1_sub", "a1_sub", 2, Disclosure::None, Some("fk:a1_sub".into()), RowRole::Item),
            HierarchyRow::node("b", "b", 0, Disclosure::Closed, Some("fk:b".into()), RowRole::Item),
            HierarchyRow::meta("", "ftr:0", 0, RowRole::Passive),
            HierarchyRow::meta("", "prose:2", 0, RowRole::Prose { block_ix: 2 }),
        ];
        let h = HierarchyList::from_rows(rows);
        assert_eq!(h.descendant_range(2), 3..6);
        assert_eq!(h.descendant_range_by_fold_key("fk:a1"), Some((3, 4..6)));
        assert_eq!(h.first_child_index(2), Some(3));
        assert_eq!(h.first_child_index(3), Some(5));
        assert_eq!(h.first_child_index(6), None);
        assert_eq!(
            h.ancestor_rails(5),
            vec![(0, "fk:a".to_string()), (1, "fk:a1".to_string())]
        );
        assert_eq!(h.enter_from_prose(0, true), Some((2, "a")));
        assert_eq!(h.enter_from_prose(8, false), Some((6, "b")));
        assert_eq!(
            h.step_vertical_with_prose(Some(2), -1, true),
            VerticalStep::Prose { block_ix: 0, from_top: false }
        );
        assert_eq!(h.step_vertical_with_prose(Some(2), -1, false), VerticalStep::None);
        assert_eq!(h.step_vertical_with_prose(Some(3), 1, true), VerticalStep::Row(5));
        assert_eq!(
            h.step_vertical_with_prose(Some(6), 1, true),
            VerticalStep::Prose { block_ix: 2, from_top: true }
        );
        assert_eq!(h.step_horizontal(6, true, true), HorizontalStep::Open(6));
        assert_eq!(h.step_horizontal(2, true, true), HorizontalStep::Focus(3));
        assert_eq!(h.step_horizontal(5, false, true), HorizontalStep::Focus(3));
        assert_eq!(h.step_horizontal(2, false, true), HorizontalStep::Close(2));
        assert_eq!(h.step_horizontal(6, false, true), HorizontalStep::None);
        let closed_ends = HierarchyList::from_rows(vec![
            HierarchyRow::meta("", "prose:0", 0, RowRole::Prose { block_ix: 0 }),
            HierarchyRow::meta("header:0", "hdr:0", 0, RowRole::Header { navigable: true }),
            HierarchyRow::node("top", "top", 0, Disclosure::Closed, Some("fk:top".into()), RowRole::Item),
            HierarchyRow::node("leaf", "leaf", 0, Disclosure::None, Some("fk:leaf".into()), RowRole::Item),
            HierarchyRow::meta("", "prose:2", 0, RowRole::Prose { block_ix: 2 }),
        ]);
        assert_eq!(
            closed_ends.step_horizontal(2, false, true),
            HorizontalStep::Prose { block_ix: 0, from_top: false }
        );
        assert_eq!(
            closed_ends.step_horizontal(3, true, true),
            HorizontalStep::Prose { block_ix: 2, from_top: true }
        );

        let u = HierarchyList::uniform(
            UniformListScrollHandle::new(),
            vec![
                HierarchyRow::node("f0", "f0", 0, Disclosure::Open, Some("f0".into()), RowRole::Group),
                HierarchyRow::node("n1", "n1", 2, Disclosure::None, None, RowRole::Item),
                HierarchyRow::node("n7", "n7", 7, Disclosure::None, None, RowRole::Item),
            ],
        );
        assert_eq!(u.row_indent_px(0, 8.0, 12.0, Some(6)), 8.0);
        assert_eq!(u.row_indent_px(1, 8.0, 12.0, Some(6)), 32.0);
        assert_eq!(u.row_indent_px(2, 8.0, 12.0, Some(6)), 80.0);
        assert_eq!(u.row_indent_px(2, 13.0, 12.0, None), 97.0);
        assert_eq!(u.row_indent_steps_px(0, 6.0, 8.0, 12.0, None), 6.0);
        assert_eq!(u.row_indent_steps_px(1, 6.0, 8.0, 12.0, None), 26.0);
        assert_eq!(u.step_and_reveal(Some(0), ListStep::By(-1), ListEdge::Wrap), Some(2));
        assert_eq!(u.step_and_reveal(Some(0), ListStep::By(-1), ListEdge::Clamp), Some(0));
        assert_eq!(u.step_cursor(None, ListStep::By(1), StepEdge::ExitStart), Some(0));
        assert_eq!(u.step_cursor(Some(0), ListStep::By(-1), StepEdge::ExitStart), None);
        assert_eq!(u.step_cursor(Some(2), ListStep::By(1), StepEdge::ExitStart), Some(2));

        let fixed_scroll = ScrollHandle::new();
        fixed_scroll.set_offset(point(px(0.0), px(-24.0)));
        let f = HierarchyList::fixed(
            fixed_scroll.clone(),
            vec![
                HierarchyRow::meta("", "hdr", 0, RowRole::Passive),
                HierarchyRow::flat("r0"),
                HierarchyRow::node("r1", "r1", 1, Disclosure::None, None, RowRole::Item),
            ],
        );
        assert_eq!(f.row_indent_steps_px(1, 6.0, 8.0, 12.0, None), 6.0);
        assert_eq!(f.row_indent_steps_px(2, 6.0, 8.0, 12.0, None), 14.0);
        assert_eq!(f.step_cursor(None, ListStep::By(1), StepEdge::ExitStart), Some(1));
        assert_eq!(f.step_cursor(Some(1), ListStep::By(-1), StepEdge::ExitStart), None);
        f.scroll_to_top();
        assert_eq!(fixed_scroll.offset().y, px(0.0));
    }
}
