//! Previews opened from a row of a list (library tree, search results,
//! backlinks card) by resting on it with Ctrl held. Each list says which row
//! is under the pointer; the wait, its delay and the rules are here.

use gpui::{Context, Entity, Pixels, Point, Task, Window};

use super::{NotePeek, PeekRequest, PeekSourceKind};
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
    let delay = {
        let card = peek.read(cx);
        if card.is_pinned() || crate::settings::current().link_preview == LinkPreviewMode::Off {
            return None;
        }
        if card.is_sidebar_active() || card.is_backlink_active() {
            motion::PEEK_RETARGET_HOVER
        } else {
            motion::LINK_PREVIEW_CTRL
        }
    };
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
