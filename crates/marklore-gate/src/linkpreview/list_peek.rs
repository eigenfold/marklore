//! Previews opened from a row of a list (library tree, search results,
//! backlinks card, index page, start page) by resting on it with Ctrl held.
//! Each list says which row is under the pointer; the wait, its delay and the
//! rules are here. The rows of the contents lists (index page, start page)
//! report to the card themselves ([`ContentsRow`]).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Div, Entity, EntityId, HitboxBehavior, HitboxId, MouseMoveEvent, Pixels, Point, Size, Stateful,
    Task, WeakEntity, Window, canvas, point, px, size,
};

use super::{NotePeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekTrigger};
use crate::floating::{Align, BoundsCell, FloatSpec, Side};
use crate::keys::primary_or_ctrl;
use crate::settings::LinkPreviewMode;
use crate::shell_style::{layout, motion, space};

/// The wait of one list before the preview of a row opens.
#[derive(Default)]
pub(crate) struct ListPeek {
    waiting: Option<(PeekSourceKind, Task<()>)>,
}

impl ListPeek {
    /// The pointer or Ctrl changed: `row` is the row under the pointer,
    /// `open` what the open card shows. Returns the row to wait for when a
    /// new wait is due; a wait for another row, or without Ctrl, ends.
    pub(crate) fn hover(
        &mut self,
        row: Option<PeekSourceKind>,
        ctrl: bool,
        open: Option<&PeekSourceKind>,
    ) -> Option<PeekSourceKind> {
        let row = row.filter(|row| ctrl && open != Some(row));
        if row.is_some() && self.waiting.as_ref().map(|(waiting, _)| waiting) == row.as_ref() {
            return None;
        }
        self.waiting = None;
        row
    }

    /// Keeps the wait for `row` that [`wait_to_peek`] started, if it did.
    pub(crate) fn wait(&mut self, row: PeekSourceKind, task: Option<Task<()>>) {
        self.waiting = task.map(|task| (row, task));
    }

    pub(crate) fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// Ends the wait; whether there was one.
    pub(crate) fn stop_waiting(&mut self) -> bool {
        self.waiting.take().is_some()
    }

    /// The wait for `row` is over: whether the list was still waiting for it.
    pub(crate) fn finish_wait(&mut self, row: &PeekSourceKind) -> bool {
        self.waiting.take_if(|(waiting, _)| *waiting == *row).is_some()
    }
}

/// Which surface owns a [`ContentsRow`] preview request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ContentsSurface {
    #[default]
    Page,
    LinkPicker,
    RepairDialog,
    BreadcrumbMenu,
    /// The panel of AI marks or the menu of AI proposals.
    AiMarks,
}

/// Check the window before borrowing the card or editor. The shell reads both.
pub(crate) fn surface_allows_peek(
    surface: ContentsSurface,
    window: &Window,
    pos: Point<Pixels>,
    cx: &App,
) -> bool {
    window
        .root::<crate::shell::Shell>()
        .flatten()
        .is_none_or(|s| s.read(cx).allows_contents_peek(surface, pos, cx))
}

/// Check the window before borrowing the card or editor. The shell reads both.
pub(crate) fn page_allows_peek(window: &Window, pos: Point<Pixels>, cx: &App) -> bool {
    surface_allows_peek(ContentsSurface::Page, window, pos, cx)
}

pub(super) fn contents_allows_peek(
    peek: &Entity<NotePeek>,
    window: &Window,
    pos: Point<Pixels>,
    cx: &App,
) -> bool {
    let surface = peek.read(cx).hovered_contents_surface();
    surface_allows_peek(surface, window, pos, cx)
}

fn bounds_union(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Bounds<Pixels> {
    let left = a.left().min(b.left());
    let top = a.top().min(b.top());
    let right = a.right().max(b.right());
    let bottom = a.bottom().max(b.bottom());
    Bounds::new(point(left, top), size(right - left, bottom - top))
}

pub(super) fn place_beside_popup(
    row_bounds: Bounds<Pixels>,
    popup_bounds: Bounds<Pixels>,
    avoid_bounds: Option<Bounds<Pixels>>,
    viewport: Size<Pixels>,
) -> (f32, f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let margin = layout::PEEK_WIN_MARGIN;
    let shell_bounds = avoid_bounds.map_or(popup_bounds, |a| bounds_union(popup_bounds, a));
    let avail_right = vw - (f32::from(shell_bounds.right()) + space::S2) - margin;
    let avail_left = (f32::from(shell_bounds.left()) - space::S2) - margin;
    if avail_right >= 240.0 || avail_left >= 240.0 {
        let use_right = avail_right >= 320.0 || avail_right >= avail_left;
        let avail_side = if use_right { avail_right } else { avail_left };
        let card_w = 560.0f32.min(avail_side).min((vw - margin * 2.0).max(240.0));
        let card_h = 440.0f32.min((vh - margin * 2.0).max(140.0));
        let edge_x = if use_right {
            shell_bounds.right() + px(space::S2)
        } else {
            shell_bounds.left() - px(space::S2)
        };
        let anchor = Bounds::new(point(edge_x, row_bounds.top()), Size::default());
        return super::place_peek_spec(FloatSpec {
            gap: 0.0,
            align: if use_right { Align::Start } else { Align::End },
            keep: Some(Side::Below),
            ..FloatSpec::in_window(anchor, size(px(card_w), px(card_h)), viewport, Side::Below)
        });
    }
    let card_w = 560.0f32.min((vw - margin * 2.0).max(240.0));
    let max_h = 440.0f32.min((vh - margin * 2.0).max(140.0));
    let room = |bounds: Bounds<Pixels>| {
        let below = vh - f32::from(bounds.bottom()) - (margin + space::S2);
        let above = f32::from(bounds.top()) - (margin + space::S2);
        (bounds, below.max(0.0), above.max(0.0))
    };
    let (keep_clear, below, above) = match room(shell_bounds) {
        full @ (_, below, above) if below.max(above) >= 140.0 => full,
        _ => room(avoid_bounds.map_or(row_bounds, |a| bounds_union(row_bounds, a))),
    };
    let side = if below >= 240.0f32.min(max_h) || below >= above { Side::Below } else { Side::Above };
    let avail_h = if side == Side::Below { below } else { above };
    let card_h = max_h.min(avail_h.max(80.0));
    super::place_peek_spec(FloatSpec {
        gap: space::S2,
        keep: Some(side),
        ..FloatSpec::in_window(keep_clear, size(px(card_w), px(card_h)), viewport, side)
    })
}

pub(super) fn after_rest<T: 'static>(
    delay: Duration,
    surface: Option<ContentsSurface>,
    window: &Window,
    cx: &Context<T>,
    ready: impl FnOnce(WeakEntity<T>, Option<Point<Pixels>>, &Window, &mut App) + 'static,
) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(delay).await;
        let _ = cx.update(|window, cx| {
            let pointer = resting_pointer(window)
                .filter(|&pos| surface.is_none_or(|s| surface_allows_peek(s, window, pos, cx)));
            ready(this, pointer, window, cx);
        });
    })
}

/// Opens the preview that `ready` asks for once the pointer has rested on a
/// row: sooner when a list's card is open already. `None` when hovering opens
/// no preview now (switched off, or the card is pinned).
pub(crate) fn wait_to_peek<T: 'static>(
    peek: &Entity<NotePeek>,
    row: &PeekSourceKind,
    window: &Window,
    cx: &mut Context<T>,
    ready: impl FnOnce(&mut T, Option<Point<Pixels>>, &mut Context<T>) -> Option<PeekRequest> + 'static,
) -> Option<Task<()>> {
    let delay = peek.read(cx).list_peek_delay()?;
    peek.update(cx, |p, _| p.cancel_leave());
    let peek = peek.clone();
    let surface = matches!(row, PeekSourceKind::BacklinkEntry { .. }).then_some(ContentsSurface::Page);
    Some(after_rest(delay, surface, window, cx, move |this, pointer, _, cx| {
        // The card reads the list's owner, so the request goes out after its update.
        if let Some(req) = this.update(cx, |owner, cx| ready(owner, pointer, cx)).ok().flatten() {
            peek.update(cx, |p, cx| p.request(req, cx));
        }
    }))
}

/// A row of a contents list whose note can be previewed. Its element tells
/// the card when the pointer comes, leaves or presses.
#[derive(Clone)]
pub(crate) struct ContentsRow {
    peek: WeakEntity<NotePeek>,
    source: PeekSourceKind,
    /// The note the row shows and its library folder. The place in the list
    /// names the row, so the row under the pointer can come to show another.
    note: Rc<RefCell<(PathBuf, Option<PathBuf>)>>,
    /// Where the row was last painted. A row that is no longer drawn keeps
    /// its bounds here, but the window forgets its hitbox.
    place: Rc<Cell<Option<(HitboxId, Bounds<Pixels>)>>>,
    location: PeekLocation,
    surface: ContentsSurface,
    popup_bounds: Option<BoundsCell>,
    avoid_bounds: Option<BoundsCell>,
    above_modal: bool,
}

impl ContentsRow {
    /// Row `key` of the list drawn by `list`; `None` when `path` is no note.
    pub(crate) fn new(
        peek: &Entity<NotePeek>,
        list: EntityId,
        key: &str,
        path: &Path,
        library_root: Option<PathBuf>,
        cx: &App,
    ) -> Option<Self> {
        if !marklore_core::treeops::is_markdown_path(path) {
            return None;
        }
        let source = PeekSourceKind::ContentsRow { list, key: key.to_string() };
        // The row under the pointer keeps its cells when the list is drawn
        // again: a card that opens later finds where the row is now, and
        // which note it shows.
        let hovered = peek.read(cx).contents.hovered.as_ref();
        let (note, place) = hovered
            .filter(|row| row.source == source)
            .map(|row| (row.note.clone(), row.place.clone()))
            .unwrap_or_default();
        *note.borrow_mut() = (path.to_path_buf(), library_root);
        Some(Self {
            peek: peek.downgrade(),
            source,
            note,
            place,
            location: PeekLocation::Top,
            surface: ContentsSurface::Page,
            popup_bounds: None,
            avoid_bounds: None,
            above_modal: false,
        })
    }

    pub(crate) fn with_location(mut self, location: PeekLocation) -> Self {
        self.location = location;
        self
    }

    pub(crate) fn in_popup(
        mut self,
        surface: ContentsSurface,
        popup_bounds: BoundsCell,
        avoid_bounds: Option<BoundsCell>,
        above_modal: bool,
    ) -> Self {
        self.surface = surface;
        self.popup_bounds = Some(popup_bounds);
        self.avoid_bounds = avoid_bounds;
        self.above_modal = above_modal;
        self
    }

    /// Notes where the row is and closes its card at a press. `el` must be
    /// `relative`.
    pub(crate) fn track(&self, el: Stateful<Div>) -> Stateful<Div> {
        let peek = self.peek.clone();
        let place = self.place.clone();
        el.capture_any_mouse_down(move |_, _, cx| {
            let _ = peek.update(cx, |p, cx| {
                p.dismiss_contents_on_press(cx);
            });
        })
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal).id,
                move |bounds, hitbox, _, _| place.set(Some((hitbox, bounds))),
            )
            .absolute()
            .inset_0(),
        )
    }

    /// [`Self::track`] for a row that does nothing else on hover.
    pub(crate) fn follow(self, el: Stateful<Div>) -> Stateful<Div> {
        self.track(el).on_hover(move |on, window, cx| self.hovered(*on, window, cx))
    }

    /// [`Self::track`] for a row that also runs `on_hover` when hover changes.
    pub(crate) fn follow_with(
        self,
        el: Stateful<Div>,
        on_hover: impl Fn(bool, &Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        self.track(el).on_hover(move |on, window, cx| {
            on_hover(*on, window, cx);
            self.hovered(*on, window, cx);
        })
    }

    /// The pointer came onto the row or left it.
    pub(crate) fn hovered(&self, on: bool, window: &Window, cx: &mut App) {
        let on = on && !window.last_input_was_touch();
        let pointer = window.mouse_position();
        let ctrl = primary_or_ctrl(&window.modifiers()) && surface_allows_peek(self.surface, window, pointer, cx);
        let _ = self.peek.update(cx, |p, cx| {
            if on {
                p.contents.hovered = Some(self.clone());
            } else {
                p.contents.hovered.take_if(|row| row.source == self.source);
            }
            p.follow_contents(ctrl, pointer, window, cx);
        });
    }

    fn painted_at(&self, pos: Point<Pixels>) -> Option<(HitboxId, Bounds<Pixels>)> {
        self.place.get().filter(|(_, bounds)| bounds.contains(&pos))
    }

    /// The bounds of the row while it is drawn under the pointer at `pos`.
    fn bounds_under(&self, pos: Point<Pixels>, window: &Window) -> Option<Bounds<Pixels>> {
        let (hitbox, bounds) = self.painted_at(pos)?;
        hitbox.should_handle_scroll(window).then_some(bounds)
    }

    /// Opens the card if the pointer still rests inside this row (and popup).
    fn request(self, pos: Point<Pixels>, window: &Window) -> Option<PeekRequest> {
        let row_bounds = self.bounds_under(pos, window)?;
        let placement = if let Some(popup_cell) = self.popup_bounds {
            let popup_bounds = popup_cell.get().filter(|b| b.contains(&pos))?;
            PeekPlacement::BesidePopup {
                row_bounds,
                popup_bounds,
                avoid_bounds: self.avoid_bounds.and_then(|c| c.get()),
            }
        } else {
            PeekPlacement::InlineRect(row_bounds)
        };
        let (path, library_root) = self.note.borrow().clone();
        Some(PeekRequest {
            placement,
            path,
            library_root,
            location: self.location,
            trigger: PeekTrigger::ListCtrlHover,
            source: self.source,
            return_focus: None,
            step: None,
            on_open: None,
            above_modal: self.above_modal,
            live_doc: None,
        })
    }
}

/// The row of a contents list under the pointer, and the wait for its card.
#[derive(Default)]
pub(super) struct ContentsPeek {
    hovered: Option<ContentsRow>,
    active_surface: Option<ContentsSurface>,
    wait: ListPeek,
}

impl NotePeek {
    /// How long the pointer rests on a row of a list before its card opens:
    /// shorter when a list's card is open already. `None` when hovering opens
    /// no preview now (switched off, or the card is pinned).
    fn list_peek_delay(&self) -> Option<Duration> {
        if self.is_pinned() || crate::settings::current().link_preview == LinkPreviewMode::Off {
            return None;
        }
        let open = self.is_sidebar_active() || self.is_backlink_active() || self.is_contents_active();
        Some(if open { motion::PEEK_RETARGET_HOVER } else { motion::LINK_PREVIEW_CTRL })
    }

    pub(super) fn is_contents_active(&self) -> bool {
        self.visible && matches!(self.source, Some(PeekSourceKind::ContentsRow { .. }))
    }

    /// The row of the contents list `list` the card is open for.
    pub(crate) fn contents_row(&self, list: EntityId) -> Option<&str> {
        match &self.source {
            Some(PeekSourceKind::ContentsRow { list: of, key }) if self.visible && *of == list => Some(key),
            _ => None,
        }
    }

    pub(crate) fn contents_surface(&self) -> Option<ContentsSurface> {
        self.is_contents_active().then_some(self.contents.active_surface).flatten()
    }

    pub(crate) fn is_surface_active(&self, surface: ContentsSurface) -> bool {
        self.contents_surface() == Some(surface)
    }

    pub(crate) fn hovered_contents_surface(&self) -> ContentsSurface {
        self.contents.hovered.as_ref().map_or(ContentsSurface::Page, |row| row.surface)
    }

    /// The pointer or Ctrl changed: waits for the row under the pointer, and
    /// closes the card soon when the pointer is on neither it nor its row.
    pub(crate) fn follow_contents(&mut self, ctrl: bool, pointer: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let ctrl = ctrl && !self.contains_pointer(pointer);
        let row = self.contents.hovered.clone();
        let open = self.source.as_ref().filter(|_| self.visible);
        let on_source = row.as_ref().is_some_and(|row| open == Some(&row.source));
        let due = self.contents.wait.hover(row.as_ref().map(|row| row.source.clone()), ctrl, open);
        if let (Some(source), Some(row)) = (due, row)
            && row.bounds_under(pointer, window).is_some()
            && let Some(delay) = self.list_peek_delay()
        {
            let path = row.note.borrow().0.clone();
            let task = after_rest(delay, Some(row.surface), window, cx, move |this, pointer, window, cx| {
                let _ = this.update(cx, |p, cx| {
                    if p.contents.wait.finish_wait(&row.source)
                        && let Some(pos) = pointer
                        && !p.contains_pointer(pos)
                        && let Some(current) = p.contents.hovered.as_ref()
                        && current.source == row.source && current.note.borrow().0 == path
                        && let Some(req) = current.clone().request(pos, window)
                    {
                        let surface = current.surface;
                        let source = req.source.clone();
                        p.request(req, cx);
                        if p.visible && p.source.as_ref() == Some(&source) {
                            p.contents.active_surface = Some(surface);
                        }
                    }
                });
            });
            self.contents.wait.wait(source, Some(task));
            self.cancel_leave();
        }
        if !self.is_contents_active() {
            return;
        }
        if on_source || self.contents.wait.is_waiting() || self.contains_pointer(pointer) {
            self.cancel_leave();
        } else {
            self.schedule_leave(cx);
        }
    }

    /// The pointer moved while the card of a contents row is open. The row
    /// may be gone, so its place says whether the pointer is still on it.
    pub(super) fn on_contents_pointer_move(&mut self, ev: &MouseMoveEvent, ctrl: bool, window: &Window, cx: &mut Context<Self>) {
        if ev.pressed_button.is_some() {
            return;
        }
        self.contents.hovered.take_if(|row| row.bounds_under(ev.position, window).is_none());
        self.follow_contents(ctrl, ev.position, window, cx);
    }

    /// Nothing opens for the row under the pointer until Ctrl goes down again.
    pub(crate) fn stop_contents_wait(&mut self) {
        self.contents.wait.stop_waiting();
    }

    // A press does not leave the row. GPUI sends no new hover until it changes.
    fn dismiss_contents_on_press(&mut self, cx: &mut Context<Self>) {
        self.stop_contents_wait();
        if self.is_contents_active() {
            self.dismiss(false, None, cx);
        }
    }

    fn close_contents_card(&mut self, cx: &mut Context<Self>) {
        // Only the popup that opened the card lets it sit above a dialog.
        self.contents.active_surface = None;
        if self.pinned {
            self.above_modal = false;
            cx.notify();
        } else {
            self.dismiss(false, None, cx);
        }
    }

    /// Ends the wait and closes the card of a contents row: of `list` only,
    /// or of any list. A pinned card stays.
    pub(crate) fn close_contents(&mut self, list: Option<EntityId>, cx: &mut Context<Self>) {
        let of_list = |source: &PeekSourceKind| match source {
            PeekSourceKind::ContentsRow { list: of, .. } => list.is_none_or(|list| list == *of),
            _ => false,
        };
        if self.contents.hovered.as_ref().is_some_and(|row| of_list(&row.source)) || list.is_none() {
            self.contents.wait.stop_waiting();
        }
        self.contents.hovered.take_if(|row| of_list(&row.source));
        if self.is_contents_active() && self.source.as_ref().is_some_and(of_list) {
            self.close_contents_card(cx);
        }
    }

    /// Ends the wait and closes the card opened from `surface`.
    pub(crate) fn close_contents_surface(&mut self, surface: ContentsSurface, cx: &mut Context<Self>) {
        if self.contents.hovered.as_ref().is_some_and(|row| row.surface == surface) {
            self.contents.wait.stop_waiting();
            self.contents.hovered = None;
        }
        if self.is_surface_active(surface) {
            self.close_contents_card(cx);
        }
    }

    pub(super) fn contents_list_ids(&self) -> (Option<EntityId>, Option<EntityId>) {
        let hovered = self.contents.hovered.as_ref().and_then(|r| match r.source {
            PeekSourceKind::ContentsRow { list, .. } => Some(list),
            _ => None,
        });
        let active = self
            .is_contents_active()
            .then(|| self.source.as_ref())
            .flatten()
            .and_then(|s| match s {
                PeekSourceKind::ContentsRow { list, .. } => Some(*list),
                _ => None,
            });
        (hovered, active)
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn is_waiting_for_contents(&self) -> bool {
        self.contents.wait.is_waiting()
    }
}

/// Capture before the editor handles a context menu or consumes Ctrl+wheel.
/// The card itself need not have been drawn yet.
pub(crate) fn contents_events(weak: WeakEntity<NotePeek>) -> impl IntoElement {
    gpui::canvas(|_, _, _| (), move |_, _, window, _| {
        let press = weak.clone();
        window.on_mouse_event(move |ev: &gpui::MouseDownEvent, phase, _, cx| {
            if phase == gpui::DispatchPhase::Capture
                && let Some(pk) = press.upgrade()
            {
                let (waiting, dismiss) = {
                    let p = pk.read(cx);
                    (
                        p.contents.wait.is_waiting(),
                        p.is_contents_active() && !p.holds_grant_dialog() && !p.contains_pointer(ev.position),
                    )
                };
                if waiting || dismiss {
                    pk.update(cx, |p, cx| {
                        p.stop_contents_wait();
                        if dismiss {
                            p.dismiss(false, None, cx);
                        }
                    });
                }
            }
        });
        let wheel = weak.clone();
        window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
            if phase == gpui::DispatchPhase::Capture
                && let Some(pk) = wheel.upgrade()
                && !pk.read(cx).contains_pointer(ev.position)
            {
                let (hovered_list, active_list) = pk.read(cx).contents_list_ids();
                if hovered_list.is_some() || active_list.is_some() {
                    let h_snap = hovered_list.map(|id| (id, crate::smooth_scroll::view_scroll_epoch(id)));
                    let a_snap = active_list
                        .filter(|id| Some(*id) != hovered_list)
                        .map(|id| (id, crate::smooth_scroll::view_scroll_epoch(id)));
                    let pk = pk.downgrade();
                    window.defer(cx, move |_, cx| {
                        let Some(pk) = pk.upgrade() else {
                            return;
                        };
                        for (id, before) in [h_snap, a_snap].into_iter().flatten() {
                            if crate::smooth_scroll::view_scroll_epoch(id) != before {
                                pk.update(cx, |p, cx| p.close_contents(Some(id), cx));
                            }
                        }
                    });
                }
            }
        });
    }).absolute().inset_0()
}

/// Where the pointer rests, for a change of Ctrl without a move; `None` once
/// it has left the window, or while another window has the focus. The test
/// window never counts as hovered.
pub(crate) fn resting_pointer(window: &Window) -> Option<Point<Pixels>> {
    (cfg!(test) || (window.is_window_active() && window.is_window_hovered())).then(|| window.mouse_position())
}

/// Shared hover-guard policy for list-opened previews (backlinks, tree, search).
/// Explicit previews ignore `link_preview == Off` and pointer presses, and any
/// press/drag inside the preview card itself (clicking pin, selecting text)
/// never dismisses the card.
pub(crate) fn list_peek_hover_blocked(
    is_explicit: bool,
    mode_off: bool,
    modal_or_menu: bool,
    dragging_pane: bool,
    pressed: bool,
    over_peek: bool,
) -> bool {
    modal_or_menu
        || dragging_pane
        || (mode_off && !is_explicit)
        || (pressed && !over_peek && !is_explicit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(row: usize) -> PeekSourceKind {
        PeekSourceKind::SearchResult { row }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_contents_row_painted_elsewhere_is_no_longer_under_the_pointer() {
        let row = ContentsRow {
            peek: WeakEntity::new_invalid(),
            source: PeekSourceKind::ContentsRow { list: EntityId::from(1u64), key: "a".into() },
            note: Rc::new(RefCell::new(("a.md".into(), None))),
            place: Rc::default(),
            location: PeekLocation::Top,
            surface: ContentsSurface::Page,
            popup_bounds: None,
            avoid_bounds: None,
            above_modal: false,
        };
        let first = Bounds::new(point(px(8.0), px(8.0)), size(px(80.0), px(24.0)));
        let next = Bounds::new(point(px(8.0), px(48.0)), first.size);
        row.place.set(Some((HitboxId::placeholder(), first)));
        let waiting = row.clone();
        row.place.set(Some((HitboxId::placeholder(), next)));
        assert!(waiting.painted_at(first.center()).is_none());
        assert!(waiting.painted_at(next.center()).is_some());
    }

    #[test]
    fn place_beside_popup_avoids_popup_row_and_companion_surface() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let overlaps = |card: (f32, f32, f32, f32), rect: Bounds<Pixels>| {
            let (cl, ct, cw, ch) = card;
            cl < f32::from(rect.right())
                && cl + cw > f32::from(rect.left())
                && ct < f32::from(rect.bottom())
                && ct + ch > f32::from(rect.top())
        };
        let vp = size(px(1280.0), px(800.0));

        // Wide window: opens to the right of the popup + avoid box.
        let popup = b(120.0, 200.0, 320.0, 200.0);
        let row = b(124.0, 208.0, 312.0, 28.0);
        let avoid = b(120.0, 160.0, 360.0, 36.0);
        let card = place_beside_popup(row, popup, Some(avoid), vp);
        assert!(card.0 >= f32::from(avoid.right()) + space::S2 - 0.5);
        assert!(!overlaps(card, popup) && !overlaps(card, avoid) && !overlaps(card, row));

        // Near right edge: flips to the left side of the popup.
        let right_popup = b(920.0, 200.0, 320.0, 200.0);
        let right_row = b(924.0, 208.0, 312.0, 28.0);
        let card_left = place_beside_popup(right_row, right_popup, None, vp);
        assert!(card_left.0 + card_left.2 <= f32::from(right_popup.left()) - space::S2 + 0.5);
        assert!(!overlaps(card_left, right_popup) && !overlaps(card_left, right_row));

        // Centered 440 px dialog in 1000 px window: fits beside it without overlapping.
        let dlg = b(280.0, 200.0, 440.0, 300.0);
        let dlg_row = b(300.0, 280.0, 400.0, 28.0);
        let card_dlg = place_beside_popup(dlg_row, dlg, None, size(px(1000.0), px(800.0)));
        assert!(!overlaps(card_dlg, dlg) && !overlaps(card_dlg, dlg_row));
        assert!(card_dlg.0 >= f32::from(dlg.right()) + space::S2 - 0.5 || card_dlg.0 + card_dlg.2 <= f32::from(dlg.left()) - space::S2 + 0.5);

        // Narrow window: keep the whole popup and companion input field clear.
        let narrow = size(px(480.0), px(700.0));
        let top_popup = b(60.0, 120.0, 360.0, 200.0);
        let top_row = b(64.0, 128.0, 352.0, 28.0);
        let top_avoid = b(60.0, 80.0, 360.0, 36.0);
        let card_below = place_beside_popup(top_row, top_popup, Some(top_avoid), narrow);
        assert!(!overlaps(card_below, top_popup));
        assert!(!overlaps(card_below, top_row) && !overlaps(card_below, top_avoid));
        assert!(card_below.1 >= f32::from(top_row.bottom()) + space::S2 - 0.5);

        let low_popup = b(60.0, 420.0, 360.0, 200.0);
        let low_row = b(64.0, 560.0, 352.0, 28.0);
        let low_avoid = b(60.0, 624.0, 360.0, 36.0);
        let card_above = place_beside_popup(low_row, low_popup, Some(low_avoid), narrow);
        assert!(!overlaps(card_above, low_popup));
        assert!(!overlaps(card_above, low_row) && !overlaps(card_above, low_avoid));
        assert!(card_above.1 + card_above.3 <= f32::from(low_row.top()) - space::S2 + 0.5);
    }

    #[test]
    fn a_wait_starts_once_per_row_and_ends_without_ctrl_or_beside_the_rows() {
        let mut peek = ListPeek::default();
        assert_eq!(peek.hover(Some(row(1)), false, None), None);
        // Ctrl goes down over the resting pointer, then the pointer moves on the same row.
        assert_eq!(peek.hover(Some(row(1)), true, None), Some(row(1)));
        peek.wait(row(1), Some(Task::ready(())));
        assert_eq!(peek.hover(Some(row(1)), true, None), None);
        assert!(peek.is_waiting());
        // Another row starts its own wait.
        assert_eq!(peek.hover(Some(row(2)), true, None), Some(row(2)));
        assert!(!peek.is_waiting());
        peek.wait(row(2), Some(Task::ready(())));
        assert_eq!(peek.hover(Some(row(2)), false, None), None);
        assert!(!peek.is_waiting());
        peek.wait(row(2), Some(Task::ready(())));
        assert_eq!(peek.hover(None, true, None), None);
        assert!(!peek.is_waiting());
    }

    #[test]
    fn the_row_of_the_open_card_is_not_waited_for() {
        let mut peek = ListPeek::default();
        assert_eq!(peek.hover(Some(row(1)), true, Some(&row(1))), None);
        assert_eq!(peek.hover(Some(row(2)), true, Some(&row(1))), Some(row(2)));
        peek.wait(row(2), Some(Task::ready(())));
        // Back on the open row: the other one no longer opens.
        assert_eq!(peek.hover(Some(row(1)), true, Some(&row(1))), None);
        assert!(!peek.is_waiting());
    }

    #[test]
    fn a_wait_finishes_only_for_its_own_row() {
        let mut peek = ListPeek::default();
        peek.wait(row(1), None);
        assert!(!peek.is_waiting());
        peek.wait(row(1), Some(Task::ready(())));
        assert!(!peek.finish_wait(&row(2)));
        assert!(peek.is_waiting());
        assert!(peek.finish_wait(&row(1)));
        assert!(!peek.finish_wait(&row(1)));
        assert!(!peek.stop_waiting());
    }
}
