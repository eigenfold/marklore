//! Back/forward reading navigation history matching Electron's
//! `src/navigation-history.js` and `src/app.js`.

use std::time::{Duration, Instant};

use gpui::{App, EntityId, KeyBinding, actions};
use marklore_core::edit::TextPath;

actions!(
    nav_history,
    [NavBack, NavForward, NavBackHardware, NavForwardHardware]
);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("Library");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("alt-left", NavBack, ctx),
        KeyBinding::new("alt-right", NavForward, ctx),
        KeyBinding::new("back", NavBackHardware, ctx),
        KeyBinding::new("forward", NavForwardHardware, ctx),
    ]);
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavAnchor {
    pub block: usize,
    pub offset_y: f32,
    pub caret_path: Option<TextPath>,
    pub caret_at: usize,
    pub target_id: Option<String>,
}

impl NavAnchor {
    pub fn same_place(&self, other: &Self) -> bool {
        self.block == other.block
            && self.caret_path == other.caret_path
            && self.caret_at == other.caret_at
            && self.target_id == other.target_id
            && (self.offset_y - other.offset_y).abs() < 0.5
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavEntry {
    pub tab_id: EntityId,
    pub anchor: NavAnchor,
}

impl NavEntry {
    pub fn same_place(&self, other: &Self) -> bool {
        self.tab_id == other.tab_id && self.anchor.same_place(&other.anchor)
    }
}

pub struct NavigationHistory {
    limit: usize,
    entries: Vec<NavEntry>,
    cursor: isize,
}

impl Default for NavigationHistory {
    fn default() -> Self {
        Self::new(200)
    }
}

impl NavigationHistory {
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            entries: Vec::new(),
            cursor: -1,
        }
    }

    pub fn update(&mut self, entry: Option<NavEntry>) {
        let Some(entry) = entry else { return };
        if self.cursor >= 0 {
            if let Some(cur) = self.entries.get_mut(self.cursor as usize) {
                if cur.tab_id == entry.tab_id {
                    *cur = entry;
                }
            }
        }
    }

    pub fn visit(&mut self, entry: NavEntry, origin: Option<NavEntry>) {
        self.update(origin);
        if self.cursor >= 0 {
            if let Some(cur) = self.entries.get(self.cursor as usize) {
                if cur.same_place(&entry) {
                    return;
                }
            }
        }
        let next_start = (self.cursor + 1).max(0) as usize;
        if next_start <= self.entries.len() {
            self.entries.truncate(next_start);
        }
        self.entries.push(entry);
        if self.entries.len() > self.limit {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() as isize - 1;
    }

    fn target(&self, direction: i32, tab_id: Option<EntityId>, current_only: bool) -> Option<usize> {
        if direction == 0 || self.entries.is_empty() {
            return None;
        }
        // With no note shown (the Start tab) back goes to the note last shown.
        let from_start = tab_id.is_none() && direction < 0;
        let mut i = if from_start { self.cursor } else { self.cursor + direction as isize };
        while i >= 0 && (i as usize) < self.entries.len() {
            let idx = i as usize;
            if !current_only || Some(self.entries[idx].tab_id) == tab_id {
                return Some(idx);
            }
            i += direction as isize;
        }
        None
    }

    pub fn can(&self, direction: i32, tab_id: Option<EntityId>, current_only: bool) -> bool {
        self.target(direction, tab_id, current_only).is_some()
    }

    pub fn go(
        &mut self,
        direction: i32,
        current: Option<NavEntry>,
        current_only: bool,
    ) -> Option<NavEntry> {
        let current_id = current.as_ref().map(|e| e.tab_id);
        let index = self.target(direction, current_id, current_only)?;
        self.update(current);
        self.cursor = index as isize;
        self.entries.get(index).cloned()
    }

    pub fn remove(&mut self, tab_id: EntityId) {
        let up_to = ((self.cursor + 1).max(0) as usize).min(self.entries.len());
        let before = self.entries[..up_to]
            .iter()
            .filter(|e| e.tab_id != tab_id)
            .count();
        self.entries.retain(|e| e.tab_id != tab_id);
        self.cursor = before as isize - 1;
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn cursor_index(&self) -> isize {
        self.cursor
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Deduplicates hardware back/forward buttons delivered simultaneously as both
/// an OS browser key (`VK_BROWSER_BACK`) and a mouse XBUTTON event within 150 ms.
#[derive(Default)]
pub struct HardwareNavDedup {
    last: Option<(i32, &'static str, Instant)>,
}

impl HardwareNavDedup {
    pub fn should_ignore(&mut self, direction: i32, source: &'static str) -> bool {
        let now = Instant::now();
        if let Some((prev_dir, prev_src, prev_at)) = self.last {
            if prev_dir == direction
                && prev_src != source
                && now.duration_since(prev_at) < Duration::from_millis(150)
            {
                return true;
            }
        }
        self.last = Some((direction, source, now));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> EntityId {
        EntityId::from(n)
    }

    fn entry(tab: u64, block: usize, target: Option<&str>) -> NavEntry {
        NavEntry {
            tab_id: id(tab),
            anchor: NavAnchor {
                block,
                offset_y: 0.0,
                caret_path: Some(TextPath::top(block)),
                caret_at: 0,
                target_id: target.map(str::to_string),
            },
        }
    }

    #[test]
    fn navigation_history_matches_electron_semantics() {
        let mut h = NavigationHistory::new(200);
        assert!(!h.can(-1, Some(id(1)), false));
        assert!(!h.can(1, Some(id(1)), false));

        h.visit(entry(1, 0, None), None);
        assert_eq!(h.len(), 1);
        assert!(!h.can(-1, Some(id(1)), false));

        // Duplicate consecutive visit is ignored
        h.visit(entry(1, 0, None), None);
        assert_eq!(h.len(), 1);

        // Jump to heading in same note (origin scrolled to block 2)
        h.visit(entry(1, 5, Some("h5")), Some(entry(1, 2, None)));
        assert_eq!(h.len(), 2);
        assert!(h.can(-1, Some(id(1)), false));

        // Switch to tab 2
        h.visit(entry(2, 0, None), Some(entry(1, 5, Some("h5"))));
        assert_eq!(h.len(), 3);
        assert_eq!(h.cursor_index(), 2);

        // Back updates current and restores tab 1 at h5
        let dest = h.go(-1, Some(entry(2, 3, None)), false).unwrap();
        assert_eq!(dest.tab_id, id(1));
        assert_eq!(dest.anchor.target_id.as_deref(), Some("h5"));
        assert!(h.can(-1, Some(id(1)), false));
        assert!(h.can(1, Some(id(1)), false));

        // Back again restores tab 1 at origin block 2
        let dest2 = h.go(-1, Some(dest), false).unwrap();
        assert_eq!(dest2.anchor.block, 2);
        assert!(!h.can(-1, Some(id(1)), false));

        // Forward returns to h5, then new visit truncates future
        let fwd = h.go(1, Some(dest2), false).unwrap();
        assert_eq!(fwd.anchor.block, 5);
        h.visit(entry(3, 0, None), Some(fwd));
        assert_eq!(h.len(), 3);
        assert!(!h.can(1, Some(id(3)), false));

        // Removing tab 1 adjusts cursor
        h.remove(id(1));
        assert_eq!(h.len(), 1);
        assert_eq!(h.cursor_index(), 0);
        assert!(!h.can(-1, Some(id(3)), false));
    }

    // Electron navigationScope "current": back/forward skip other notes.
    #[test]
    fn current_scope_skips_other_notes_and_limit_drops_oldest() {
        let mut h = NavigationHistory::new(200);
        h.visit(entry(1, 0, None), None);
        h.visit(entry(2, 0, None), None);
        h.visit(entry(1, 4, Some("x")), None);
        assert!(h.can(-1, Some(id(1)), true));
        let dest = h.go(-1, Some(entry(1, 4, Some("x"))), true).unwrap();
        assert_eq!((dest.tab_id, dest.anchor.block), (id(1), 0));
        assert_eq!(h.cursor_index(), 0);
        assert!(!h.can(-1, Some(id(1)), true));
        assert!(h.can(1, Some(id(1)), true));

        let mut small = NavigationHistory::new(3);
        for b in 0..5 {
            small.visit(entry(1, b, None), None);
        }
        assert_eq!(small.len(), 3);
        assert_eq!(small.cursor_index(), 2);
    }

    // On the Start tab the note last shown is one step back, not two.
    #[test]
    fn back_without_a_shown_note_goes_to_the_note_last_shown() {
        let mut h = NavigationHistory::new(200);
        h.visit(entry(1, 0, None), None);
        assert!(h.can(-1, None, false));
        assert_eq!(h.go(-1, None, false).unwrap().tab_id, id(1));
        assert!(!h.can(-1, Some(id(1)), false));

        h.visit(entry(2, 0, None), None);
        assert!(!h.can(1, None, false));
        assert_eq!(h.go(-1, None, false).unwrap().tab_id, id(2));
        assert_eq!(h.go(-1, Some(entry(2, 0, None)), false).unwrap().tab_id, id(1));
        assert!(!h.can(-1, None, true));
    }

    // A side button reported both as a key and a mouse button counts once.
    #[test]
    fn hardware_input_from_two_sources_counts_once() {
        let mut d = HardwareNavDedup::default();
        assert!(!d.should_ignore(-1, "key"));
        assert!(d.should_ignore(-1, "mouse"));
        assert!(!d.should_ignore(1, "mouse"));
        assert!(!d.should_ignore(1, "mouse"));
    }
}
