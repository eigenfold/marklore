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
    App, Bounds, Context, Div, Entity, EntityId, HitboxBehavior, HitboxId, MouseMoveEvent, Pixels, Point, Stateful,
    Task, WeakEntity, Window, canvas,
};

use super::{NotePeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekTrigger};
use crate::keys::primary_or_ctrl;
use crate::settings::LinkPreviewMode;
use crate::shell_style::motion;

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

/// Check the window before borrowing the card or editor. The shell reads both.
pub(crate) fn page_allows_peek(window: &Window, pos: Point<Pixels>, cx: &App) -> bool {
    window.root::<crate::shell::Shell>().flatten().is_none_or(|s| s.read(cx).allows_page_peek(pos, cx))
}

pub(super) fn after_rest<T: 'static>(
    delay: Duration,
    on_page: bool,
    window: &Window,
    cx: &Context<T>,
    ready: impl FnOnce(WeakEntity<T>, Option<Point<Pixels>>, &Window, &mut App) + 'static,
) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(delay).await;
        let _ = cx.update(|window, cx| {
            let pointer = resting_pointer(window).filter(|&pos| !on_page || page_allows_peek(window, pos, cx));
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
    let on_page = matches!(row, PeekSourceKind::BacklinkEntry { .. });
    Some(after_rest(delay, on_page, window, cx, move |this, pointer, _, cx| {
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
        if !crate::links::is_note_path(path) {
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
        Some(Self { peek: peek.downgrade(), source, note, place })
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

    /// The pointer came onto the row or left it.
    pub(crate) fn hovered(&self, on: bool, window: &Window, cx: &mut App) {
        let on = on && !window.last_input_was_touch();
        let pointer = window.mouse_position();
        let ctrl = primary_or_ctrl(&window.modifiers()) && page_allows_peek(window, pointer, cx);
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

    fn request(self, pos: Point<Pixels>, window: &Window) -> Option<PeekRequest> {
        let placement = PeekPlacement::InlineRect(self.bounds_under(pos, window)?);
        let (path, library_root) = self.note.borrow().clone();
        Some(PeekRequest {
            placement,
            path,
            library_root,
            location: PeekLocation::Top,
            trigger: PeekTrigger::ListCtrlHover,
            source: self.source,
            return_focus: None,
            step: None,
            on_open: None,
            above_modal: false,
            live_doc: None,
        })
    }
}

/// The row of a contents list under the pointer, and the wait for its card.
#[derive(Default)]
pub(super) struct ContentsPeek {
    hovered: Option<ContentsRow>,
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
            let task = after_rest(delay, true, window, cx, move |this, pointer, window, cx| {
                let _ = this.update(cx, |p, cx| {
                    if p.contents.wait.finish_wait(&row.source)
                        && let Some(pos) = pointer
                        && !p.contains_pointer(pos)
                        && let Some(current) = p.contents.hovered.as_ref()
                        && current.source == row.source && current.note.borrow().0 == path
                        && let Some(req) = current.clone().request(pos, window)
                    {
                        p.request(req, cx);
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
            self.dismiss(false, None, cx);
        }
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
        window.on_mouse_event(move |_: &gpui::MouseDownEvent, phase, _, cx| {
            if phase == gpui::DispatchPhase::Capture
                && let Some(pk) = press.upgrade()
                && pk.read(cx).contents.wait.is_waiting()
            {
                pk.update(cx, |p, _| p.stop_contents_wait());
            }
        });
        let wheel = weak.clone();
        window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, _, cx| {
            if phase == gpui::DispatchPhase::Capture
                && let Some(pk) = wheel.upgrade()
                && (pk.read(cx).contents.hovered.is_some() || pk.read(cx).is_contents_active())
                && !pk.read(cx).contains_pointer(ev.position)
            {
                pk.update(cx, |p, cx| p.close_contents(None, cx));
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
        use gpui::{point, px, size};

        let row = ContentsRow {
            peek: WeakEntity::new_invalid(),
            source: PeekSourceKind::ContentsRow { list: EntityId::from(1u64), key: "a".into() },
            path: "a.md".into(),
            library_root: None,
            place: Rc::default(),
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
