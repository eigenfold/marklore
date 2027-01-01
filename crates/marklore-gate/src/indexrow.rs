//! Shared hierarchy list (`HierarchyList`) and row chrome for tree-like lists:
//! move-folder chooser (`treedialogs/`), folder index (`indexview/`),
//! start-page library contents (`startcontents.rs`), export plan/picker
//! (`export_dialog/`), document heading outline (`outline.rs`), and library
//! search results (`libsearch.rs`), and the library sidebar (`tree.rs`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
#[cfg(feature = "shot")]
use std::rc::Rc;

use gpui::prelude::*;
#[cfg(feature = "shot")]
use gpui::{Bounds, canvas};
use gpui::{
    AnyElement, App, Div, EntityId, FontWeight, Hsla, ListAlignment, ListOffset, ListState,
    MouseButton, Pixels, ScrollHandle, ScrollStrategy, SharedString, Stateful,
    UniformListScrollHandle, Window, div, point, px, uniform_list,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::foldguide::{SlotGuide, guide_ink};
use crate::icons::{self, Icon};
use crate::motion::{self, FoldClip, FoldKey};
use crate::scrollbar::{self, Scrollbar};
use crate::shell_style::{index_page as ix_css, radius, sidebar, space, tabular_nums, ui_font};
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
    Body,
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
        let depth = self.row(ix).map_or(0, |r| max_depth.map_or(r.depth, |m| r.depth.min(m)));
        indent_steps_px(depth, base, first_step, step)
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

    /// `resized`: every row was given another size since the list was last synced.
    pub(crate) fn sync_variable_list(
        &mut self,
        list: &mut ListState,
        scrollbar: Option<&Scrollbar>,
        next_rows: Vec<HierarchyRow>,
        make_hints: impl FnOnce() -> Vec<Pixels>,
        can_splice: bool,
        resized: bool,
        restored_top: Option<ListOffset>,
        fold_anchors: &[usize],
    ) -> Option<(usize, usize, usize)> {
        let prev = std::mem::replace(&mut self.rows, Self::from_rows(next_rows).rows);
        let total = self.rows.len();
        // Retained rows follow this exact splice. A fresh list retains none.
        let splice = if can_splice {
            if resized {
                if let Some(sb) = scrollbar {
                    sb.cancel(list);
                }
                scrollbar::forget_heights(list);
            }
            let mut lo = 0;
            while lo < prev.len() && lo < total && prev[lo].splice_key == self.rows[lo].splice_key {
                lo += 1;
            }
            let (mut old_hi, mut new_hi) = (prev.len(), total);
            while old_hi > lo && new_hi > lo && prev[old_hi - 1].splice_key == self.rows[new_hi - 1].splice_key {
                old_hi -= 1;
                new_hi -= 1;
            }
            let changed = lo < old_hi || lo < new_hi;
            if changed {
                if let Some(sb) = scrollbar {
                    sb.cancel(list);
                }
                list.splice(lo..old_hi, new_hi - lo);
            }
            if changed || resized {
                scrollbar::set_item_height_hints(list, make_hints());
            }
            // A resized list measures every row again as it is.
            if !resized {
                let (rm_lo, rm_hi) = (lo.saturating_sub(1), new_hi.max(lo).min(total));
                if changed && rm_lo < rm_hi {
                    list.remeasure_items(rm_lo..rm_hi);
                }
                for &a in fold_anchors.iter().filter(|&&a| a < total) {
                    list.remeasure_items(a..(a + 1));
                }
            }
            Some((lo, old_hi, new_hi))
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
            None
        };
        self.backing = HierarchyBacking::Variable(list.clone());
        splice
    }

    pub(crate) fn mount_fixed(
        &self,
        el: Stateful<Div>,
        smooth_id: &'static str,
        on_scroll: Option<crate::smooth_scroll::OnScrollHook>,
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
            .child(crate::smooth_scroll::wheel_for_handle(smooth_id, scroll, on_scroll))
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
            None,
            |ix, row| {
                let body = render_row(ix, row);
                if row.depth == 0 { body } else { div().w_full().pl(px(indent_px(row.depth))).child(body).into_any_element() }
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

/// The left room of a row at `depth` in a list that starts at `base`.
pub(crate) fn indent_steps_px(depth: usize, base: f32, first_step: f32, step: f32) -> f32 {
    match depth {
        0 => base,
        d => base + first_step + ((d - 1) as f32) * step,
    }
}

/// Whether an entry at `depth` has pages under it, given the depth of the entry
/// after it in the folder's list.
pub(crate) fn has_pages(depth: usize, next: Option<usize>) -> bool {
    next.is_some_and(|next| next > depth)
}

/// Whether the row of a library entry has an arrow.
pub(crate) fn entry_expandable(directory: bool, has_pages: bool) -> bool {
    directory || has_pages
}

pub(crate) fn indent_px(depth: usize) -> f32 {
    depth as f32 * (sidebar::STEP + sidebar::GUIDE)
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
    ui: crate::shell_style::UiScale,
    row_step_h: impl Fn(usize) -> f32,
    mut render_child: impl FnMut(usize) -> AnyElement,
) -> Option<AnyElement> {
    let frame = motion::fold_state(owner, &key)?;
    let build = frame.need_measure || (frame.cur_h > 0.5 && frame.cur_opacity > 0.001);
    let content = if build && child_count > 0 {
        let rh = ui.row_h;
        let max_b = viewport_h + rh * 2.0;
        let budget = if frame.need_measure { max_b } else { (frame.cur_h + rh * 2.0).min(max_b) };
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

pub(crate) fn excerpt_size(nav_size: f32) -> f32 {
    nav_size - 1.0
}

/// The text shown as a row's excerpt (cleaned of raw Markdown / inline math),
/// or empty when the row shows none (missing entries and folders).
pub(crate) fn row_excerpt_text<'a>(
    missing: bool,
    is_folder: bool,
    rest: &'a str,
    cached: Option<&'a str>,
) -> Cow<'a, str> {
    if missing || is_folder {
        return Cow::Borrowed("");
    }
    let trimmed = rest.trim();
    if !trimmed.is_empty() {
        Cow::Owned(marklore_core::index_list::plain_excerpt_text(trimmed))
    } else {
        Cow::Borrowed(cached.unwrap_or(""))
    }
}

/// Shared excerpt width, font size, and line height for drawing and estimation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ExcerptMetrics {
    pub font_px: f32,
    pub line_height: f32,
    pub avail_w: f32,
}

pub(crate) fn excerpt_metrics(
    col_w: f32,
    depth: usize,
    ui: crate::shell_style::UiScale,
) -> ExcerptMetrics {
    let indent = indent_px(depth);
    let overhead = ix_css::TWISTY_W + sidebar::NOTE_RIGHT + ix_css::ROW_BORDER * 2.0;
    ExcerptMetrics {
        font_px: excerpt_size(ui.sm.size),
        line_height: ui.md.line_height,
        avail_w: col_w - indent - overhead,
    }
}

/// Estimated wrapped line count for an excerpt drawn with `m`: 0 for empty
/// text, at least 1 for non-empty text, with no upper cap (matching drawing).
pub(crate) fn estimate_excerpt_lines(text: &str, m: ExcerptMetrics) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let cap_w = m.avail_w.max(m.font_px.max(1.0));
    let text_w = crate::sections::text_width_hint(text, m.font_px);
    (text_w / cap_w).ceil().max(1.0)
}

/// Only a visible excerpt below the title adds to the tree row.
pub(crate) fn row_height(excerpt_lines: f32, ui: crate::shell_style::UiScale) -> f32 {
    if excerpt_lines > 0.0 {
        ui.row_h + ix_css::EXCERPT_BELOW_MT + ui.md.line_height * excerpt_lines
    } else {
        ui.row_h
    }
}

/// What `rows` list, at every depth.
pub(crate) fn listed_targets<T: Copy>(
    rows: &[T],
    target: &impl Fn(T) -> Option<String>,
    children: &impl Fn(T) -> Vec<T>,
) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut todo = rows.to_vec();
    while let Some(row) = todo.pop() {
        out.extend(target(row));
        todo.extend(children(row));
    }
    out
}

/// What is listed `above` and what `rows` add to it, at every depth.
pub(crate) fn also_listed<'a, T: Copy>(
    above: &'a HashSet<String>,
    rows: &[T],
    target: &impl Fn(T) -> Option<String>,
    children: &impl Fn(T) -> Vec<T>,
) -> Cow<'a, HashSet<String>> {
    joined(above, listed_targets(rows, target, children))
}

/// What is listed `above`, and `more`.
pub(crate) fn joined(above: &HashSet<String>, mut more: HashSet<String>) -> Cow<'_, HashSet<String>> {
    if more.is_empty() {
        return Cow::Borrowed(above);
    }
    more.extend(above.iter().cloned());
    Cow::Owned(more)
}

/// `rows` without those `listed` has already. What such a row holds takes its place.
pub(crate) fn rows_not_listed<T: Copy>(
    rows: &[T],
    listed: &HashSet<String>,
    target: &impl Fn(T) -> Option<String>,
    children: &impl Fn(T) -> Vec<T>,
) -> Vec<T> {
    let mut out = Vec::with_capacity(rows.len());
    for &row in rows {
        if target(row).is_some_and(|t| listed.contains(&t)) {
            out.extend(rows_not_listed(&children(row), listed, target, children));
        } else {
            out.push(row);
        }
    }
    out
}

/// What the rows lead to that `rows_not_listed` moves up, at every depth: they stand beside the
/// row that is `listed` already, which must not list them once more.
pub(crate) fn moved_up_targets<T: Copy>(
    rows: &[T],
    listed: &HashSet<String>,
    target: &impl Fn(T) -> Option<String>,
    children: &impl Fn(T) -> Vec<T>,
) -> HashSet<String> {
    let mut out = HashSet::new();
    for &row in rows {
        let held = children(row);
        if target(row).is_some_and(|t| listed.contains(&t)) {
            out.extend(listed_targets(&held, target, children));
        } else {
            out.extend(moved_up_targets(&held, listed, target, children));
        }
    }
    out
}

/// How many rows `rows_not_listed` leaves, at every depth.
pub(crate) fn count_not_listed<T: Copy>(
    rows: &[T],
    listed: &HashSet<String>,
    target: &impl Fn(T) -> Option<String>,
    children: &impl Fn(T) -> Vec<T>,
) -> usize {
    rows_not_listed(rows, listed, target, children)
        .into_iter()
        .map(|row| 1 + count_not_listed(&children(row), listed, target, children))
        .sum()
}

/// The number a closed folder shows: the `nested` pages listed under it and its `own`, once they
/// are read. Before that the `counted` ones stand in, unless some of them may be `listed` above
/// the folder's contents as well: some target listed above lies inside the `folder` (both in the
/// same normalized form, with forward slashes). Zero: no number is known.
pub(crate) fn closed_count(
    nested: usize,
    own: Option<usize>,
    counted: Option<usize>,
    folder: &str,
    listed: &HashSet<String>,
) -> usize {
    match (own, counted) {
        (Some(own), _) => nested + own,
        (None, Some(0)) => nested,
        (None, Some(n)) if nested == 0 && !listed_inside(folder, listed) => n,
        _ => 0,
    }
}

/// Whether some target in `listed` lies strictly inside `folder`; both in the same normalized form.
fn listed_inside(folder: &str, listed: &HashSet<String>) -> bool {
    let folder = folder.trim_end_matches('/');
    listed.iter().any(|t| t.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/')))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Folder,
    Note,
    Missing,
    UnlistedGroup,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowLook {
    pub size: f32,
    pub line_height: f32,
    pub weight: FontWeight,
    pub ink: Hsla,
}

/// `unlisted`: the index leaves the row out, which only mutes its ink.
pub(crate) fn row_look(kind: RowKind, unlisted: bool, ui: crate::shell_style::UiScale, p: &Palette) -> RowLook {
    let (size, line_height, weight, ink) = match kind {
        RowKind::Folder => (ui.sm.size, ui.md.line_height, FontWeight::SEMIBOLD, p.ink),
        RowKind::Note => (ui.sm.size, ui.md.line_height, sidebar::ROW_WEIGHT, p.ink),
        RowKind::Missing => (ui.sm.size, ui.md.line_height, sidebar::ROW_WEIGHT, p.danger),
        RowKind::UnlistedGroup => {
            let xs = ui.xs;
            (xs.size, xs.line_height, xs.weight, p.muted)
        }
    };
    let ink = if unlisted && kind != RowKind::Missing { p.muted } else { ink };
    RowLook { size, line_height, weight, ink }
}

pub(crate) fn rail_axis_x_px(anc_depth: usize) -> f32 {
    indent_px(anc_depth) + sidebar::STEP
}

pub(crate) fn render_twisty(
    twisty_id: SharedString,
    arrow_id: SharedString,
    expandable: bool,
    closed: bool,
    fold_key: &str,
    guide: Option<&SlotGuide>,
    ui: crate::shell_style::UiScale,
    p: &Palette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    #[cfg(feature = "shot")] on_bounds: Option<Box<dyn Fn(Bounds<Pixels>)>>,
) -> AnyElement {
    if expandable {
        let marker_col = p.muted;
        let tw = div()
            .id(twisty_id)
            .relative()
            .flex_none()
            .w(px(ix_css::TWISTY_W))
            .h(px(ui.index_inner_h))
            .pl(px(sidebar::ROW_LEFT))
            .pr(px(sidebar::ARROW_GAP))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(motion::disclosure(arrow_id, !closed, move |_| {
                icons::icon(Icon::ChevronRight, sidebar::ARROW_SIZE, marker_col)
            }))
            .children(guide.map(|guide| guide.triangle(fold_key, closed)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            });
        #[cfg(feature = "shot")]
        let tw = match on_bounds {
            Some(cb) => {
                tw.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| cb(bounds),
                    )
                    .absolute()
                    .inset_0(),
                )
            }
            None => tw,
        };
        tw.into_any_element()
    } else {
        div()
            .flex_none()
            .w(px(ix_css::TWISTY_W))
            .h(px(ui.index_inner_h))
            .into_any_element()
    }
}

pub(crate) fn render_folder_icon(ui: crate::shell_style::UiScale, p: &Palette) -> AnyElement {
    div()
        .flex_none()
        .h(px(ui.index_inner_h))
        .mr(px(sidebar::ARROW_GAP))
        .flex()
        .items_center()
        .child(icons::icon(Icon::Folder, icons::STANDARD_GLYPH, p.muted))
        .into_any_element()
}

pub(crate) fn render_title(
    id: SharedString,
    title: String,
    look: &RowLook,
    allow_link_hover: bool,
    tip: Option<String>,
    p: &Palette,
    cx: &App,
) -> AnyElement {
    let accent = p.accent;
    let debug_id = id.clone();
    div()
        .id(id)
        .debug_selector(move || debug_id.to_string())
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .font(ui_font(cx))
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

/// Hint shown when a link matches several names differing only in letter case.
pub(crate) fn ambiguous_link_hint() -> &'static str {
    marklore_core::i18n::t("请按文件名的实际大小写修改链接")
}

/// Entry title with the ambiguity hint appended.
pub(crate) fn ambiguous_row_title(title: &str) -> String {
    format!("{title} · {}", ambiguous_link_hint())
}

pub(crate) fn render_missing_tag(ui: crate::shell_style::UiScale, p: &Palette, cx: &App) -> AnyElement {
    let xs = ui.xs;
    div()
        .flex_none()
        .px(px(space::S1))
        .rounded(px(radius::SM))
        .bg(p.danger_soft)
        .font(ui_font(cx))
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .font_weight(FontWeight::NORMAL)
        .text_color(p.danger)
        .child(marklore_core::i18n::t("不存在"))
        .into_any_element()
}

pub(crate) fn render_count(
    count: usize,
    hide_on_group_hover: Option<(SharedString, bool)>,
    ui: crate::shell_style::UiScale,
    p: &Palette,
    cx: &App,
) -> AnyElement {
    let xs = ui.xs;
    let label = marklore_core::i18n::t_plural(count, "{n} 页", "{n} page", "{n} pages");
    let cnt = div()
        .flex_none()
        .pl(px(space::S1))
        .font(ui_font(cx))
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .font_features(tabular_nums())
        .text_color(p.muted)
        .when_some(hide_on_group_hover, |d, (group_name, focused)| {
            d.group_hover(group_name, |s| s.opacity(0.0))
                .when(focused, |f| f.opacity(0.0))
        })
        .child(label);
    div().flex_none().ml_auto().h(px(ui.index_inner_h)).flex().items_center().child(cnt).into_any_element()
}

/// The row's piece of the line of each folder it is in, at rest. `guide` gets
/// their places, and `foldguide::render_row_guides` lights them.
pub(crate) fn render_ancestor_rails(
    ancestor_rails: &[(usize, String)],
    guide: Option<&SlotGuide>,
    p: &Palette,
    #[cfg(feature = "shot")] on_bounds: Option<Rc<dyn Fn(String, Bounds<Pixels>)>>,
) -> Vec<AnyElement> {
    let mut rails = Vec::with_capacity(ancestor_rails.len() + 1);
    for ancestor in ancestor_rails {
        let rail_el = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(rail_axis_x_px(ancestor.0)))
            .w(px(sidebar::GUIDE))
            .bg(guide_ink(p, false, false));
        #[cfg(feature = "shot")]
        let rail_el = match &on_bounds {
            Some(cb) => {
                let cb = cb.clone();
                let rkey = ancestor.1.clone();
                rail_el.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| cb(rkey.clone(), bounds),
                    )
                    .absolute()
                    .inset_0(),
                )
            }
            None => rail_el,
        };
        rails.push(rail_el.into_any_element());
    }
    if !ancestor_rails.is_empty() {
        rails.extend(guide.map(|guide| guide.lines(ancestor_rails)));
    }
    rails
}

/// `below`: the page shows excerpts under its rows (see `row_height`).
pub(crate) fn row_shell(
    row_id: SharedString,
    group_name: SharedString,
    folder: bool,
    below: bool,
    border_color: Hsla,
    bg_color: Option<Hsla>,
    clickable: bool,
    ui: crate::shell_style::UiScale,
    p: &Palette,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = p.hover;
    div()
        .id(row_id)
        .group(group_name)
        .relative()
        .w_full()
        .pr(px(if folder { sidebar::FOLDER_RIGHT } else { sidebar::NOTE_RIGHT }))
        .rounded(px(sidebar::RADIUS))
        .border(px(ix_css::ROW_BORDER))
        .border_color(border_color)
        .when_some(bg_color, |d, bg| d.bg(bg))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .flex_row()
        .when(below, |d| d.items_start())
        .when(!below, |d| d.h(px(ui.row_h)).items_center())
        .when(clickable, |d| d.cursor_pointer())
}

pub(crate) fn wrap_row_with_rails(
    row_el: AnyElement,
    rails: Vec<AnyElement>,
    depth: usize,
    top_pad: f32,
    max_w: Option<Pixels>,
) -> AnyElement {
    let left_indent = indent_px(depth);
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
        let ui = crate::shell_style::ui_scale_for(12);
        let folder = row_look(RowKind::Folder, false, ui, &p);
        assert_eq!(
            (folder.size, folder.line_height, folder.weight, folder.ink),
            (12.0, 20.0, FontWeight::SEMIBOLD, p.ink)
        );

        let note = row_look(RowKind::Note, false, ui, &p);
        assert_eq!(
            (note.size, note.line_height, note.weight, note.ink),
            (12.0, 20.0, FontWeight::NORMAL, p.ink)
        );

        let miss = row_look(RowKind::Missing, false, ui, &p);
        assert_eq!(
            (miss.size, miss.line_height, miss.weight, miss.ink),
            (12.0, 20.0, FontWeight::NORMAL, p.danger)
        );

        let grp = row_look(RowKind::UnlistedGroup, false, ui, &p);
        assert_eq!(
            (grp.size, grp.line_height, grp.weight, grp.ink),
            (11.0, 16.0, FontWeight::NORMAL, p.muted)
        );

        // Left out by the index: only the ink tells it, a folder keeps its weight.
        assert_eq!(row_look(RowKind::Note, true, ui, &p), RowLook { ink: p.muted, ..note });
        assert_eq!(row_look(RowKind::Folder, true, ui, &p), RowLook { ink: p.muted, ..folder });
        assert_eq!(row_look(RowKind::Missing, true, ui, &p), miss);
    }

    #[test]
    fn names_follow_the_tree_and_excerpts_are_one_pixel_smaller() {
        let p = palette_for(Theme::Light);
        for nav in [10u16, 12, 14] {
            let ui = crate::shell_style::ui_scale_for(nav);
            for kind in [RowKind::Folder, RowKind::Note, RowKind::Missing] {
                let look = row_look(kind, false, ui, &p);
                assert_eq!((look.size, look.line_height), (ui.sm.size, ui.md.line_height));
            }
            assert_eq!(excerpt_size(ui.sm.size), ui.sm.size - 1.0);
            assert_eq!(row_look(RowKind::UnlistedGroup, false, ui, &p).size, ui.xs.size);
        }
    }

    #[test]
    fn a_row_is_as_high_as_its_parts() {
        // The tree row includes the border, the excerpt adds its gap and line boxes.
        let ui = crate::shell_style::ui_scale_for(12);
        assert_eq!(row_height(0.0, ui), 28.0);
        assert_eq!(row_height(1.0, ui), 49.0);
        assert_eq!(row_height(2.0, ui), 69.0);
        assert_eq!(ui.index_inner_h + 2.0 * ix_css::ROW_BORDER, ui.row_h);
        assert_eq!(ix_css::TWISTY_W, 21.0);
    }

    #[test]
    fn row_excerpt_text_and_line_estimate_clean_markdown_and_uncap_long_text() {
        let ui = crate::shell_style::ui_scale_for(12);
        let md_rest = "**重要** [说明](https://example.com/a/b/c/d/e/f/g/h/i/j.md)";
        let cleaned = row_excerpt_text(false, false, md_rest, Some("fallback"));
        assert_eq!(cleaned.as_ref(), "重要 说明");
        let narrow = excerpt_metrics(180.0, 0, ui);
        assert_eq!(estimate_excerpt_lines(&cleaned, narrow), 1.0);

        // Missing entries and folders show no excerpt even if `rest` and `cached` are non-empty.
        assert_eq!(row_excerpt_text(true, false, md_rest, Some("cached")).as_ref(), "");
        assert_eq!(row_excerpt_text(false, true, md_rest, Some("cached")).as_ref(), "");
        assert_eq!(estimate_excerpt_lines("", narrow), 0.0);

        // Empty/whitespace `rest` falls back to cached excerpt.
        assert_eq!(row_excerpt_text(false, false, "   ", Some("cached")).as_ref(), "cached");
        assert_eq!(row_excerpt_text(false, false, "", None).as_ref(), "");
        assert_eq!(estimate_excerpt_lines("x", narrow), 1.0);

        // Twelve-line text is not capped at 8 lines, and narrowing `col_w` grows the estimate.
        let twelve = "abcde文".repeat(190);
        let wide_m = excerpt_metrics(680.0, 0, ui);
        let wide_lines = estimate_excerpt_lines(&twelve, wide_m);
        assert_eq!(wide_lines, 12.0);
        assert!(wide_lines > 8.0);
        assert!(estimate_excerpt_lines(&twelve, excerpt_metrics(340.0, 0, ui)) > wide_lines);
    }

    #[test]
    fn a_page_listed_twice_is_left_out_once_and_counted_once() {
        // Each row: what it leads to, and its parent.
        type Row = (Option<&'static str>, Option<usize>);
        fn list(rows: &[Row], listed: &HashSet<String>) -> (Vec<usize>, usize) {
            let target = |i: usize| rows[i].0.map(str::to_string);
            let children = |i: usize| (0..rows.len()).filter(|&c| rows[c].1 == Some(i)).collect::<Vec<_>>();
            let roots: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].1.is_none()).collect();
            (
                rows_not_listed(&roots, listed, &target, &children),
                count_not_listed(&roots, listed, &target, &children),
            )
        }
        let nested: [Row; 2] = [(Some("a"), None), (Some("b"), Some(0))];
        let listed = listed_targets(
            &[0usize],
            &|i: usize| nested[i].0.map(str::to_string),
            &|i: usize| if i == 0 { vec![1] } else { Vec::new() },
        );
        assert_eq!(listed, HashSet::from(["a".to_string(), "b".to_string()]));

        // A level that adds nothing passes on what it was given; the next one adds its own.
        let (no_rows, no_children) = (Vec::<usize>::new(), |_: usize| Vec::<usize>::new());
        assert_eq!(*also_listed(&listed, &no_rows, &|_: usize| None, &no_children), listed);
        let deeper = also_listed(&listed, &[0], &|_: usize| Some("e".to_string()), &no_children);
        assert_eq!(*deeper, HashSet::from(["a".to_string(), "b".to_string(), "e".to_string()]));

        // `a` goes, the page under it stays; `b` goes from under `d`; a row that leads nowhere stays.
        let own: [Row; 5] =
            [(Some("a"), None), (Some("c"), Some(0)), (Some("d"), None), (Some("b"), Some(2)), (None, None)];
        assert_eq!(list(&own, &listed), (vec![1, 2, 4], 3));
        assert_eq!(list(&own, &HashSet::new()), (vec![0, 2, 4], 5));

        // Only what a row that goes held has moved up, at any depth.
        let moved = |rows: &[Row]| {
            let target = |i: usize| rows[i].0.map(str::to_string);
            let children = |i: usize| (0..rows.len()).filter(|&c| rows[c].1 == Some(i)).collect::<Vec<_>>();
            let roots: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].1.is_none()).collect();
            moved_up_targets(&roots, &listed, &target, &children)
        };
        assert_eq!(moved(&own), HashSet::from(["c".to_string()]));
        let deep: [Row; 4] = [(Some("d"), None), (Some("b"), Some(0)), (Some("e"), Some(1)), (Some("f"), Some(2))];
        assert_eq!(moved(&deep), HashSet::from(["e".to_string(), "f".to_string()]));
        assert!(moved(&[(Some("d"), None), (Some("e"), Some(0))]).is_empty());
    }

    #[test]
    fn a_closed_folder_counts_what_was_read_before_what_was_counted() {
        let none = HashSet::new();
        let above = HashSet::from(["lib/a/b/x.md".to_string()]);
        let f = "lib/a/b";
        assert_eq!(closed_count(1, Some(2), Some(9), f, &above), 3);
        assert_eq!(closed_count(0, Some(0), Some(9), f, &none), 0);
        assert_eq!(closed_count(0, None, Some(4), f, &none), 4);
        // Some of the four may be nested here, or listed further up inside the folder: no number.
        assert_eq!(closed_count(1, None, Some(4), f, &above), 0);
        assert_eq!(closed_count(0, None, Some(4), f, &above), 0);
        assert_eq!(closed_count(1, None, None, f, &above), 0);
        assert_eq!(closed_count(1, None, Some(0), f, &above), 1);
        // What is listed above outside the folder, the folder itself or a sibling with the same
        // start included, leaves the stored number alone.
        let outside = HashSet::from(
            ["lib/a/b".to_string(), "lib/a/guide.md".to_string(), "lib/a/bc/x.md".to_string()],
        );
        assert_eq!(closed_count(0, None, Some(4), f, &outside), 4);
        assert_eq!(closed_count(0, None, Some(4), "lib/a/b/", &above), 0);
    }

    #[test]
    fn indent_and_rail_axis_align_under_parent_twisty() {
        assert_eq!(indent_px(0), 0.0);
        assert_eq!(indent_px(1), 13.0);
        assert_eq!(rail_axis_x_px(0), 12.0);
        assert_eq!(rail_axis_x_px(1), 25.0);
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
