//! Painted hit data carries the revision it was painted at (ARCHITECTURE.md
//! "Versioned derived data"). `PaintRev` is that stamp and says when a paint
//! no longer shows the text; `HitMap<T>` is hit data with its stamp, whose
//! lookup `get` finds nothing once the text moved on.

use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;

/// The revision a paint showed; `NONE` (`u64::MAX`) before the first paint
/// and while one is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaintRev(u64);

impl PaintRev {
    pub(crate) const NONE: PaintRev = PaintRev(u64::MAX);

    pub(crate) fn at(rev: u64) -> PaintRev {
        PaintRev(rev)
    }

    /// The paint does not show revision `rev`: a source edit is still
    /// pending, or `rev` was committed (or a paint began) since.
    pub(crate) fn is_stale(self, source_pending: bool, rev: u64) -> bool {
        source_pending || self.0 != rev
    }

    /// A handler made by the paint of `paint_rev` is out of date at `rev`:
    /// the text moved on since that paint, or the paint does not show it.
    pub(crate) fn hit_is_stale(self, source_pending: bool, rev: u64, paint_rev: u64) -> bool {
        rev != paint_rev || self.is_stale(source_pending, rev)
    }
}

/// `PaintRev::is_stale` for callers that keep the stamp as a bare `u64`
/// (ctxmenu.rs, modes.rs, settings_ui/template_input.rs).
pub(crate) fn is_preview_paint_stale(source_pending: bool, painted_doc_rev: u64, doc_rev: u64) -> bool {
    PaintRev::at(painted_doc_rev).is_stale(source_pending, doc_rev)
}

/// `PaintRev::hit_is_stale` for callers that keep the stamp as a bare `u64`.
#[cfg(test)]
pub(crate) fn is_preview_hit_stale(source_pending: bool, painted_doc_rev: u64, doc_rev: u64, paint_rev: u64) -> bool {
    PaintRev::at(painted_doc_rev).hit_is_stale(source_pending, doc_rev, paint_rev)
}

/// What a `HitMap` holds; emptied when a paint begins.
pub(crate) trait HitItems {
    fn clear_items(&mut self);
}

impl<T> HitItems for Vec<T> {
    fn clear_items(&mut self) {
        self.clear();
    }
}

impl<K, V, S> HitItems for HashMap<K, V, S> {
    fn clear_items(&mut self) {
        self.clear();
    }
}

struct Stamped<T> {
    rev: PaintRev,
    items: T,
}

/// Hit data (boxes and layouts) painted at one revision. Clones share it, so
/// the paint code fills the same map the handlers look up.
pub(crate) struct HitMap<T>(Rc<RefCell<Stamped<T>>>);

impl<T> Clone for HitMap<T> {
    fn clone(&self) -> Self {
        HitMap(self.0.clone())
    }
}

impl<T: Default> Default for HitMap<T> {
    fn default() -> Self {
        HitMap(Rc::new(RefCell::new(Stamped { rev: PaintRev::NONE, items: T::default() })))
    }
}

impl<T> HitMap<T> {
    /// The items, if they were painted at `rev`; `None` once `rev` moved on.
    pub(crate) fn get(&self, rev: u64) -> Option<Ref<'_, T>> {
        Ref::filter_map(self.0.borrow(), |s| (s.rev == PaintRev(rev)).then_some(&s.items)).ok()
    }

    /// Adds to the items while they still belong to the paint of `rev`.
    pub(crate) fn record(&self, rev: u64, f: impl FnOnce(&mut T)) {
        let mut s = self.0.borrow_mut();
        if s.rev == PaintRev(rev) {
            f(&mut s.items);
        }
    }

    /// The items whatever their revision: for reports of what was painted
    /// (test scripts), never to decide what a press hits.
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn borrow(&self) -> Ref<'_, T> {
        Ref::map(self.0.borrow(), |s| &s.items)
    }
}

impl<T: HitItems> HitMap<T> {
    /// Begins the paint of `rev`: the items emptied, to be filled again.
    pub(crate) fn begin(&self, rev: u64) -> RefMut<'_, T> {
        let mut s = self.0.borrow_mut();
        s.items.clear_items();
        s.rev = PaintRev(rev);
        RefMut::map(s, |s| &mut s.items)
    }

    /// Drops the items: nothing is found until the next `begin`.
    pub(crate) fn invalidate(&self) {
        let mut s = self.0.borrow_mut();
        s.items.clear_items();
        s.rev = PaintRev::NONE;
    }
}

/// Runs `flush` before the next frame is drawn, and before any key pressed until
/// then: pointer moves wait for the frame, input must not overtake them. Dropping
/// what is returned ends the part for keys.
pub(crate) fn before_frame_or_key<T: 'static>(
    flush: fn(&mut T, &mut gpui::Context<T>),
    window: &gpui::Window,
    cx: &mut gpui::Context<T>,
) -> gpui::Subscription {
    let (frame, keys) = (cx.weak_entity(), cx.weak_entity());
    window.on_next_frame(move |_, cx| {
        let _ = frame.update(cx, flush);
    });
    cx.intercept_keystrokes(move |_, _, cx| {
        let _ = keys.update(cx, flush);
    })
}

#[cfg(test)]
mod tests {
    use super::{HitMap, PaintRev};
    use std::collections::HashMap;

    #[test]
    fn hit_map_finds_items_only_at_the_painted_revision() {
        let hits: HitMap<HashMap<usize, u32>> = HitMap::default();
        assert!(hits.get(0).is_none(), "nothing before the first paint");
        hits.begin(3).insert(0, 10);
        let painter = hits.clone();
        painter.record(3, |m| {
            m.insert(1, 11);
        });
        assert_eq!(hits.get(3).map(|m| m.len()), Some(2));
        assert!(hits.get(4).is_none(), "a newer revision finds nothing");
        painter.record(4, |m| {
            m.insert(2, 12);
        });
        assert_eq!(hits.borrow().len(), 2, "a paint of another revision does not record");
        hits.begin(4);
        assert!(hits.get(3).is_none());
        assert_eq!(hits.get(4).map(|m| m.len()), Some(0));
        hits.invalidate();
        assert!(hits.get(4).is_none());
    }

    #[test]
    fn preview_paint_stale_covers_committed_but_unpainted_revisions() {
        assert!(!PaintRev::at(5).is_stale(false, 5));
        assert!(PaintRev::at(5).is_stale(true, 5));
        // Debounce committed (source_pending == false) before repaint -> still stale!
        assert!(PaintRev::at(5).is_stale(false, 6));
        assert!(PaintRev::NONE.is_stale(false, 1));
    }

    #[test]
    fn stale_preview_hit_rejects_text_controls_and_context_menu_while_fresh_allows() {
        let targets = ["text", "checkbox", "fold", "sort", "math", "link", "context_menu"];
        for target in targets {
            assert!(PaintRev::at(5).hit_is_stale(true, 5, 5), "{target}: pending source edit must drop");
            assert!(PaintRev::at(4).hit_is_stale(false, 5, 5), "{target}: unpainted revision must drop");
            assert!(PaintRev::NONE.hit_is_stale(false, 5, 5), "{target}: in-progress paint sentinel must drop");
            assert!(PaintRev::at(5).hit_is_stale(false, 5, 4), "{target}: handler from older paint_rev must drop");
            assert!(!PaintRev::at(5).hit_is_stale(false, 5, 5), "{target}: fresh painted revision must pass");
        }
    }
}
