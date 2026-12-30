//! Controller methods on `NotePeek` for the pinned floating reference window:
//! pin/unpin, header drag & 8-way resize, history navigation, quoting & link
//! insertion, and file rename/move/delete/live-edit lifecycle.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(feature = "shot")]
use gpui::Bounds;
use gpui::{Context, FocusHandle, ListOffset, Pixels, Point, Size, Window, px};
use marklore_core::backlinks::same_path;
use marklore_core::treeops;

use crate::shell_style::{layout, motion};

use super::arrival::Arrival;
use super::card_render::PeekCtxMenu;
use super::float_win::{
    self, DragKind, DragSession, FloatRect, PeekHistoryEntry, PinnedSessionRect, ResizeEdge,
};
use super::prep::{preview_name, preview_name_with_heading, preview_path_label};
use super::{NotePeek, PeekLocation};

impl NotePeek {
    pub(super) fn notify_card_view(&self, cx: &mut Context<Self>) {
        self.card_view.update(cx, |_, cx| cx.notify());
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(crate) fn is_drag_active(&self) -> bool {
        self.drag.is_some_and(|d| d.activated)
    }

    pub(crate) fn has_ctx_menu(&self) -> bool {
        self.ctx_menu.is_some()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn is_source_deleted(&self) -> bool {
        self.source_deleted
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.pinned && self.history.can_go_back()
    }

    pub(crate) fn contains_pointer(&self, pos: Point<Pixels>) -> bool {
        if !self.visible {
            return false;
        }
        self.card_bounds.get().is_some_and(|b| b.contains(&pos))
            || self.outer_bounds.get().is_some_and(|b| b.contains(&pos))
            || self
                .ctx_menu
                .as_ref()
                .and_then(|m| m.bounds.get())
                .is_some_and(|b| b.contains(&pos))
    }

    pub(crate) fn set_return_focus(&mut self, focus: Option<FocusHandle>) {
        if focus.is_some() {
            self.return_focus = focus;
        }
    }

    pub(super) fn resolved_rect(&self, viewport: Size<Pixels>, cx: &gpui::App) -> FloatRect {
        let vw = f32::from(viewport.width);
        let vh = f32::from(viewport.height);
        if self.pinned {
            if let Some(sr) = self.session_rect {
                return float_win::clamp_to_viewport(
                    sr.preferred,
                    vw,
                    vh,
                    sr.snap_right,
                    sr.snap_bottom,
                );
            }
            let (_, _, edit_toolbar) = (self.host.active_note_info)(cx);
            let guides = (self.host.snap_guides)(vw, cx);
            return float_win::default_pinned_rect(vw, vh, edit_toolbar, guides);
        }
        if let Some(ur) = self.unpinned_rect {
            return float_win::clamp_to_viewport(ur, vw, vh, false, false);
        }
        let (l, t, w, h) = super::place_peek_card(self.placement, viewport);
        FloatRect::new(l, t, w, h)
    }

    pub(super) fn remeasure_preserving_scroll(&self) {
        if let Some(loaded) = &self.loaded {
            let top = loaded.list.logical_scroll_top();
            let (inner_w, viewport_h) = self.preview_card_metrics();
            self.reestimate_loaded_for(inner_w, viewport_h);
            loaded.list.scroll_to(top);
        }
    }

    pub(crate) fn toggle_pin(&mut self, window: Option<&Window>, cx: &mut Context<Self>) -> bool {
        if !self.visible {
            return false;
        }
        let vp = window
            .map(|w| w.viewport_size())
            .unwrap_or_else(|| gpui::size(px(1280.0), px(800.0)));
        let vw = f32::from(vp.width);
        let vh = f32::from(vp.height);
        self.ctx_menu = None;
        if !self.pinned {
            self.pinned = true;
            self.leave_timer = None;
            self.step = None;
            self.unpinned_rect = None;
            if self.session_rect.is_none() {
                let (_, _, edit_toolbar) = (self.host.active_note_info)(cx);
                let guides = (self.host.snap_guides)(vw, cx);
                let def = float_win::default_pinned_rect(vw, vh, edit_toolbar, guides);
                let snap_right = (def.right() - (vw - layout::PEEK_WIN_MARGIN)).abs() < 1.0;
                self.session_rect = Some(PinnedSessionRect {
                    preferred: def,
                    snap_right,
                    snap_bottom: false,
                });
            }
            self.remeasure_preserving_scroll();
        } else {
            let cur = self.resolved_rect(vp, cx);
            self.pinned = false;
            self.drag = None;
            self.unpinned_rect = Some(cur);
            self.history.clear();
        }
        cx.notify();
        self.pinned
    }

    pub(super) fn start_header_drag(
        &mut self,
        pos: Point<Pixels>,
        click_count: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        self.ctx_menu = None;
        if click_count == 2 && self.pinned {
            self.toggle_double_click_rect(window, cx);
            return;
        }
        let origin = self.resolved_rect(window.viewport_size(), cx);
        self.drag = Some(DragSession {
            kind: DragKind::Move,
            start_x: f32::from(pos.x),
            start_y: f32::from(pos.y),
            origin,
            activated: false,
        });
    }

    pub(super) fn start_resize_drag(
        &mut self,
        edge: ResizeEdge,
        pos: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible || !self.pinned {
            return;
        }
        self.ctx_menu = None;
        let origin = self.resolved_rect(window.viewport_size(), cx);
        self.drag = Some(DragSession {
            kind: DragKind::Resize(edge),
            start_x: f32::from(pos.x),
            start_y: f32::from(pos.y),
            origin,
            activated: true,
        });
        self.last_resize_remeasure = Some(Instant::now());
        self.notify_card_view(cx);
    }

    pub(crate) fn update_drag(
        &mut self,
        pos: Point<Pixels>,
        left_down: bool,
        alt_held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !left_down {
            return self.finish_drag(cx);
        }
        let Some(mut drag) = self.drag else {
            return false;
        };
        let dx = f32::from(pos.x) - drag.start_x;
        let dy = f32::from(pos.y) - drag.start_y;
        let vp = window.viewport_size();
        let vw = f32::from(vp.width);
        let vh = f32::from(vp.height);

        if !drag.activated {
            if dx.hypot(dy) <= motion::LINK_PREVIEW_REST_SLOP_PX {
                return true;
            }
            drag.activated = true;
            if !self.pinned {
                // Auto-pin in place from the card's current bounds with zero jump.
                self.pinned = true;
                self.leave_timer = None;
                self.step = None;
                self.unpinned_rect = None;
                self.session_rect = Some(PinnedSessionRect {
                    preferred: drag.origin,
                    snap_right: false,
                    snap_bottom: false,
                });
                cx.notify();
            }
        }

        match drag.kind {
            DragKind::Move => {
                let guides = (self.host.snap_guides)(vw, cx);
                let (next, snap_right, snap_bottom) =
                    float_win::apply_drag(drag.origin, dx, dy, vw, vh, guides, alt_held);
                self.session_rect = Some(PinnedSessionRect {
                    preferred: next,
                    snap_right,
                    snap_bottom,
                });
                self.last_custom_rect = Some(next);
                self.drag = Some(drag);
                self.notify_card_view(cx); // zero Shell/Editor re-render!
            }
            DragKind::Resize(edge) => {
                let prev_w = self
                    .session_rect
                    .map(|r| r.preferred.width)
                    .unwrap_or(drag.origin.width);
                let next = float_win::apply_resize(drag.origin, edge, dx, dy, vw, vh);
                let snap_right = (next.right() - (vw - layout::PEEK_WIN_MARGIN)).abs() < 1.0;
                let snap_bottom = (next.bottom() - (vh - layout::PEEK_WIN_MARGIN)).abs() < 1.0;
                self.session_rect = Some(PinnedSessionRect {
                    preferred: next,
                    snap_right,
                    snap_bottom,
                });
                self.last_custom_rect = Some(next);
                self.drag = Some(drag);
                if (next.width - prev_w).abs() >= 1.0 {
                    let now = Instant::now();
                    let due = self.last_resize_remeasure.is_none_or(|t| {
                        now.duration_since(t) >= Duration::from_millis(motion::PEEK_RESIZE_REMEASURE_MS)
                    });
                    if due {
                        self.last_resize_remeasure = Some(now);
                        self.remeasure_preserving_scroll();
                    }
                }
                self.notify_card_view(cx);
            }
        }
        true
    }

    pub(crate) fn finish_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if matches!(drag.kind, DragKind::Resize(_)) {
            self.remeasure_preserving_scroll();
        }
        self.last_resize_remeasure = None;
        self.notify_card_view(cx);
        true
    }

    pub(super) fn toggle_double_click_rect(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.pinned {
            return;
        }
        let vp = window.viewport_size();
        let vw = f32::from(vp.width);
        let vh = f32::from(vp.height);
        let (_, _, edit_toolbar) = (self.host.active_note_info)(cx);
        let guides = (self.host.snap_guides)(vw, cx);
        let def = float_win::default_pinned_rect(vw, vh, edit_toolbar, guides);
        let cur = self.resolved_rect(vp, cx);
        if cur.approx_eq(def) {
            if let Some(custom) = self.last_custom_rect.filter(|c| !c.approx_eq(def)) {
                let clamped = float_win::clamp_to_viewport(custom, vw, vh, false, false);
                self.session_rect = Some(PinnedSessionRect {
                    preferred: clamped,
                    snap_right: false,
                    snap_bottom: false,
                });
            }
        } else {
            self.last_custom_rect = Some(cur);
            let snap_right = (def.right() - (vw - layout::PEEK_WIN_MARGIN)).abs() < 1.0;
            self.session_rect = Some(PinnedSessionRect {
                preferred: def,
                snap_right,
                snap_bottom: false,
            });
        }
        self.remeasure_preserving_scroll();
        self.notify_card_view(cx);
    }

    pub(crate) fn nudge_pinned(&mut self, dx: f32, dy: f32, window: &Window, cx: &mut Context<Self>) {
        if !self.pinned {
            return;
        }
        let vp = window.viewport_size();
        let vw = f32::from(vp.width);
        let vh = f32::from(vp.height);
        let cur = self.resolved_rect(vp, cx);
        let next = float_win::nudge_move(cur, dx, dy, vw, vh);
        self.session_rect = Some(PinnedSessionRect {
            preferred: next,
            snap_right: false,
            snap_bottom: false,
        });
        self.last_custom_rect = Some(next);
        self.notify_card_view(cx);
    }

    pub(crate) fn reset_pinned_rect(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.pinned {
            return;
        }
        let vp = window.viewport_size();
        let vw = f32::from(vp.width);
        let vh = f32::from(vp.height);
        let (_, _, edit_toolbar) = (self.host.active_note_info)(cx);
        let guides = (self.host.snap_guides)(vw, cx);
        let def = float_win::default_pinned_rect(vw, vh, edit_toolbar, guides);
        let snap_right = (def.right() - (vw - layout::PEEK_WIN_MARGIN)).abs() < 1.0;
        self.session_rect = Some(PinnedSessionRect {
            preferred: def,
            snap_right,
            snap_bottom: false,
        });
        self.remeasure_preserving_scroll();
        self.notify_card_view(cx);
    }

    pub(crate) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.end_selection_drag() {
            self.notify_card_view(cx);
            return true;
        }
        if self.ctx_menu.is_some() {
            self.close_ctx_menu(cx);
            return true;
        }
        let close = !self.pinned || self.card_focus.is_focused(window);
        if close {
            self.dismiss(true, Some(window), cx);
        }
        close
    }

    pub(super) fn current_history_entry(&self) -> Option<PeekHistoryEntry> {
        let path = self.active_path.clone()?;
        let (scroll_item, scroll_offset) = self.loaded.as_ref().map_or((0, 0.0), |l| {
            let t = l.list.logical_scroll_top();
            (t.item_ix, f32::from(t.offset_in_item))
        });
        Some(PeekHistoryEntry {
            path,
            location: self.current_location.clone(),
            scroll_item,
            scroll_offset,
        })
    }

    pub(super) fn push_current_to_history(&mut self) {
        if let Some(entry) = self.current_history_entry() {
            self.history.push(entry);
        }
    }

    pub(crate) fn navigate_pinned_in_place(
        &mut self,
        path: PathBuf,
        location: PeekLocation,
        cx: &mut Context<Self>,
    ) {
        if !self.visible || !self.pinned {
            return;
        }
        self.push_current_to_history();
        self.load_pinned_target(path, location, None, cx);
    }

    pub(crate) fn go_history_back(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.pinned {
            return false;
        }
        let Some(cur) = self.current_history_entry() else {
            return false;
        };
        let Some(prev) = self.history.go_back(cur) else {
            return false;
        };
        let restore = ListOffset {
            item_ix: prev.scroll_item,
            offset_in_item: px(prev.scroll_offset),
        };
        self.load_pinned_target(prev.path, prev.location, Some(restore), cx);
        true
    }

    pub(crate) fn go_history_forward(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.pinned {
            return false;
        }
        let Some(cur) = self.current_history_entry() else {
            return false;
        };
        let Some(next) = self.history.go_forward(cur) else {
            return false;
        };
        let restore = ListOffset {
            item_ix: next.scroll_item,
            offset_in_item: px(next.scroll_offset),
        };
        self.load_pinned_target(next.path, next.location, Some(restore), cx);
        true
    }

    fn load_pinned_target(
        &mut self,
        path: PathBuf,
        location: PeekLocation,
        restore_scroll: Option<ListOffset>,
        cx: &mut Context<Self>,
    ) {
        self.load_task = None;
        self.upgrade_task = None;
        self.leave_timer = None;
        self.retarget_timer = None;
        self.ctx_menu = None;
        self.source_deleted = false;
        self.step = None;
        self.on_open = None;
        self.href = None;
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.active_path = Some(path.clone());
        self.current_location = location.clone();
        // Back or forward, the place was seen before.
        self.arrival = if restore_scroll.is_some() { Arrival::settled() } else { Arrival::at_place(self.visible) };
        self.pending_restore_scroll = restore_scroll;
        let rel = preview_path_label(&path, self.library_root.as_deref());
        self.path_label = if Path::new(&rel).is_absolute() {
            preview_name(&path)
        } else {
            rel
        };
        self.title = preview_name(&path);
        self.status = marklore_core::i18n::t("正在读取…").to_string();
        self.loading = true;
        self.loaded = None;
        self.start_load(path, None, location, gen_id, cx);
    }

    pub(crate) fn open_ctx_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.end_selection_drag();
        self.ctx_menu = Some(PeekCtxMenu::new(pos));
        self.notify_card_view(cx);
    }

    pub(crate) fn close_ctx_menu(&mut self, cx: &mut Context<Self>) {
        if self.ctx_menu.take().is_some() {
            self.notify_card_view(cx);
        }
    }

    pub(super) fn current_anchor_str(&self) -> Option<&str> {
        match &self.current_location {
            PeekLocation::Anchor(a) if !a.is_empty() => Some(a.as_str()),
            _ => None,
        }
    }

    pub(crate) fn has_non_empty_selection(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| {
            l.selection
                .borrow()
                .as_ref()
                .is_some_and(|s| !s.is_empty())
        })
    }

    pub(crate) fn can_insert_link_now(&self, cx: &gpui::App) -> bool {
        if self.source_deleted || self.active_path.is_none() {
            return false;
        }
        (self.host.active_note_info)(cx).1
    }

    pub(crate) fn copy_as_quote(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let selected = self.loaded.as_ref()?.selected_text()?;
        if selected.is_empty() {
            return None;
        }
        let target = self.active_path.as_deref()?;
        let (active_note, _, _) = (self.host.active_note_info)(cx);
        let href = float_win::relative_markdown_href(
            active_note.as_deref(),
            target,
            self.current_anchor_str(),
        );
        let quoted = float_win::format_quote_with_source(&selected, &self.title, &href);
        crate::editor::copy_text_or_test(&quoted, cx);
        self.close_ctx_menu(cx);
        Some(quoted)
    }

    pub(crate) fn insert_link_to_active(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.source_deleted {
            return;
        }
        let Some(target) = self.active_path.clone() else {
            return;
        };
        let (active_note, can_insert, _) = (self.host.active_note_info)(cx);
        if !can_insert {
            return;
        }
        let href = float_win::relative_markdown_href(
            active_note.as_deref(),
            &target,
            self.current_anchor_str(),
        );
        let label = self.title.clone();
        self.close_ctx_menu(cx);
        let cb = self.host.on_insert_link.clone();
        window.defer(cx, move |w, cx| {
            cb(label, href, w, cx);
        });
    }

    pub(crate) fn on_paths_moved(&mut self, moves: &[(PathBuf, PathBuf)], twins: &treeops::CaseTwins, cx: &mut Context<Self>) {
        if moves.is_empty() {
            return;
        }
        let moves_str: Vec<(String, String)> = moves
            .iter()
            .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
            .collect();
        self.history.follow_moves(&moves_str, twins);
        if let Some((base, _)) = &mut self.href {
            let moved = twins.moved_path(&base.to_string_lossy(), &moves_str);
            *base = PathBuf::from(moved);
        }
        // Drop cache entries whose paths moved so stale paths are never served.
        self.cache.retain(|b| {
            !moves.iter().any(|(from, _)| {
                let fk = marklore_core::backlinks::path_key(from);
                b.key.contains(&fk)
            })
        });
        let Some(cur) = self.active_path.clone() else {
            return;
        };
        let old_s = cur.to_string_lossy().into_owned();
        let next_s = twins.moved_path(&old_s, &moves_str);
        if next_s == old_s {
            return;
        }
        let next = PathBuf::from(&next_s);
        self.active_path = Some(next.clone());
        let heading = self.loaded.as_ref().and_then(|l| marklore_core::breadcrumb::leading_h1_title(&l.doc));
        self.title = preview_name_with_heading(&next, heading.as_deref());
        let rel = preview_path_label(&next, self.library_root.as_deref());
        self.path_label = if Path::new(&rel).is_absolute() {
            preview_name(&next)
        } else {
            rel
        };
        if let Some(loaded) = &mut self.loaded {
            loaded.note_path = next.clone();
        }
        self.source_deleted = false;
        // Invalidate both the first result and any full-text upgrade. The
        // host is still applying the rename, so look up its live tab later.
        self.generation = self.generation.wrapping_add(1);
        if self.visible && (self.loading || self.loaded.is_none() || self.load_task.is_some() || self.upgrade_task.is_some() || self.live_refresh_task.is_some()) {
            self.upgrade_task = None;
            self.live_refresh_task = None;
            if let Some(loaded) = &self.loaded && loaded.user_scrolled.get() {
                self.pending_restore_scroll = Some(loaded.list.logical_scroll_top());
            }
            let generation = self.generation;
            self.load_task = Some(cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |pk, cx| {
                    if pk.visible && !pk.source_deleted && pk.generation == generation {
                        pk.start_load(next, None, pk.current_location.clone(), generation, cx);
                    }
                });
            }));
        }
        cx.notify();
    }

    /// What stood at `deleted_path` is gone; `twins` are beside it.
    pub(crate) fn on_path_deleted(&mut self, deleted_path: &Path, twins: &treeops::CaseTwins, cx: &mut Context<Self>) {
        let del_s = deleted_path.to_string_lossy().into_owned();
        let del_key = marklore_core::backlinks::path_key(deleted_path);
        self.cache.retain(|b| !b.key.contains(&del_key));
        let Some(cur) = self.active_path.as_ref() else {
            return;
        };
        let cur_s = cur.to_string_lossy().into_owned();
        if !twins.under(&cur_s, &del_s) {
            return;
        }
        if !self.pinned {
            self.dismiss(false, None, cx);
            return;
        }
        self.source_deleted = true;
        self.load_task = None;
        self.upgrade_task = None;
        self.live_refresh_task = None;
        cx.notify();
    }

    /// Debounce-refreshes a pinned window when the same note is being edited
    /// in an open tab, preserving `logical_scroll_top()`.
    pub(crate) fn schedule_live_refresh(&mut self, edited_path: &Path, cx: &mut Context<Self>) {
        if !self.visible || !self.pinned || self.source_deleted {
            return;
        }
        let Some(cur) = self.active_path.as_ref() else {
            return;
        };
        if edited_path.as_os_str().is_empty() || !same_path(cur, edited_path) {
            return;
        }
        let target = cur.clone();
        self.live_refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion::PEEK_LIVE_REFRESH).await;
            let _ = this.update(cx, |pk, cx| {
                pk.live_refresh_task = None;
                if !pk.visible || !pk.pinned || pk.source_deleted {
                    return;
                }
                if pk.active_path.as_deref().is_none_or(|p| !same_path(p, &target)) {
                    return;
                }
                let scroll = pk.loaded.as_ref().map(|l| l.list.logical_scroll_top());
                let loc = pk.current_location.clone();
                pk.generation = pk.generation.wrapping_add(1);
                let gen_id = pk.generation;
                pk.pending_restore_scroll = scroll;
                pk.start_load(target, None, loc, gen_id, cx);
            });
        }));
    }

    /// Checks external disk changes affecting the pinned note (deletion or
    /// modification on disk) without blocking the UI thread.
    pub(crate) fn on_disk_changed(&mut self, changed_paths: Option<&[PathBuf]>, cx: &mut Context<Self>) {
        if !self.visible || !self.pinned {
            return;
        }
        let Some(cur) = self.active_path.clone() else {
            return;
        };
        if let Some(paths) = changed_paths {
            let cur_s = cur.to_string_lossy().into_owned();
            let relevant = paths.iter().any(|p| {
                let ps = p.to_string_lossy().into_owned();
                same_path(p, &cur) || treeops::is_under(&cur_s, &ps)
            });
            if !relevant {
                return;
            }
        }
        let check_path = cur.clone();
        let gen_at_start = self.generation;
        cx.spawn(async move |this, cx| {
            let gone = cx
                .background_executor()
                .spawn(async move { (!check_path.exists()).then(|| treeops::CaseTwins::read([&check_path])) })
                .await;
            let _ = this.update(cx, |pk, cx| {
                if !pk.visible || !pk.pinned || pk.generation != gen_at_start {
                    return;
                }
                if pk.active_path.as_deref().is_none_or(|p| !same_path(p, &cur)) {
                    return;
                }
                if let Some(twins) = gone {
                    pk.on_path_deleted(&cur, &twins, cx);
                } else if pk.source_deleted {
                    pk.source_deleted = false;
                    let scroll = pk.loaded.as_ref().map(|l| l.list.logical_scroll_top());
                    let loc = pk.current_location.clone();
                    pk.generation = pk.generation.wrapping_add(1);
                    let gen_id = pk.generation;
                    pk.pending_restore_scroll = scroll;
                    pk.start_load(cur, None, loc, gen_id, cx);
                }
            });
        })
        .detach();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn ctx_menu_bounds(&self) -> Option<Bounds<Pixels>> {
        self.ctx_menu.as_ref().and_then(|m| m.bounds.get())
    }
}
