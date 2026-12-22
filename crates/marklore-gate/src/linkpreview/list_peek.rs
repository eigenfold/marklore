//! Previews opened from a row of a list (library tree, search results,
//! backlinks card, index page, start page) by resting on it with Ctrl held.
//! Each list says which row is under the pointer; the wait, its delay and the
//! rules are here. The rows of the contents lists (index page, start page)
//! report to the card themselves ([`ContentsRow`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, EntityId, MouseMoveEvent, Pixels, Point, Stateful, Task, WeakEntity, Window,
};

use super::{NotePeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekTrigger};
use crate::floating::{BoundsCell, record_bounds};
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

/// Opens the preview that `ready` asks for once the pointer has rested on a
/// row: sooner when a list's card is open already. `None` when hovering opens
/// no preview now (switched off, or the card is pinned).
pub(crate) fn wait_to_peek<T: 'static>(
    peek: &Entity<NotePeek>,
    cx: &mut Context<T>,
    ready: impl FnOnce(&mut T, &mut Context<T>) -> Option<PeekRequest> + 'static,
) -> Option<Task<()>> {
    let delay = peek.read(cx).list_peek_delay()?;
    peek.update(cx, |p, _| p.cancel_leave());
    let peek = peek.clone();
    Some(cx.spawn(async move |this, cx| {
        cx.background_executor().timer(delay).await;
        // The card reads the list's owner, so the request goes out after its update.
        if let Some(req) = this.update(cx, ready).ok().flatten() {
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
    path: PathBuf,
    library_root: Option<PathBuf>,
    bounds: BoundsCell,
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
        // The row under the pointer keeps its cell when the list is drawn
        // again: a card that opens later finds where the row is now.
        let hovered = peek.read(cx).contents.hovered.as_ref();
        let bounds = hovered.filter(|row| row.source == source).map(|row| row.bounds.clone()).unwrap_or_default();
        Some(Self { peek: peek.downgrade(), source, path: path.to_path_buf(), library_root, bounds })
    }

    /// Notes where the row is and closes its card at a press. `el` must be
    /// `relative`.
    pub(crate) fn track(&self, el: Stateful<Div>) -> Stateful<Div> {
        let peek = self.peek.clone();
        el.capture_any_mouse_down(move |_, _, cx| {
            let _ = peek.update(cx, |p, cx| {
                p.contents.hovered = None;
                p.close_contents(None, cx);
            });
        })
        .child(record_bounds(self.bounds.clone(), None))
    }

    /// [`Self::track`] for a row that does nothing else on hover.
    pub(crate) fn follow(self, el: Stateful<Div>) -> Stateful<Div> {
        self.track(el).on_hover(move |on, window, cx| self.hovered(*on, window, cx))
    }

    /// The pointer came onto the row or left it.
    pub(crate) fn hovered(&self, on: bool, window: &Window, cx: &mut App) {
        let on = on && !window.last_input_was_touch();
        let (ctrl, pointer) = (primary_or_ctrl(&window.modifiers()), window.mouse_position());
        let _ = self.peek.update(cx, |p, cx| {
            if on {
                p.contents.hovered = Some(self.clone());
            } else {
                p.contents.hovered.take_if(|row| row.source == self.source);
            }
            p.follow_contents(ctrl, pointer, cx);
        });
    }

    fn request(self) -> Option<PeekRequest> {
        Some(PeekRequest {
            placement: PeekPlacement::InlineRect(self.bounds.get()?),
            path: self.path,
            library_root: self.library_root,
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
    pub(crate) fn follow_contents(&mut self, ctrl: bool, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        let row = self.contents.hovered.clone();
        let open = self.source.as_ref().filter(|_| self.visible);
        let on_source = row.as_ref().is_some_and(|row| open == Some(&row.source));
        let due = self.contents.wait.hover(row.as_ref().map(|row| row.source.clone()), ctrl, open);
        if let (Some(source), Some(row)) = (due, row)
            && let Some(delay) = self.list_peek_delay()
        {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |p, cx| {
                    if p.contents.wait.finish_wait(&row.source)
                        && let Some(req) = row.request()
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
    pub(super) fn on_contents_pointer_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if ev.pressed_button.is_some() {
            return;
        }
        self.contents.hovered.take_if(|row| !row.bounds.get().is_some_and(|b| b.contains(&ev.position)));
        self.follow_contents(primary_or_ctrl(&ev.modifiers), ev.position, cx);
    }

    /// Nothing opens for the row under the pointer until Ctrl goes down again.
    pub(crate) fn stop_contents_wait(&mut self) {
        self.contents.wait.stop_waiting();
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
        if list.is_some() {
            self.contents.hovered.take_if(|row| of_list(&row.source));
        }
        if self.is_contents_active() && self.source.as_ref().is_some_and(of_list) {
            self.dismiss(false, None, cx);
        }
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn is_waiting_for_contents(&self) -> bool {
        self.contents.wait.is_waiting()
    }
}

/// Where the pointer rests, for a change of Ctrl without a move; `None` once
/// it has left the window. The test window never counts as hovered.
pub(crate) fn resting_pointer(window: &Window) -> Option<Point<Pixels>> {
    (cfg!(test) || window.is_window_hovered()).then(|| window.mouse_position())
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
