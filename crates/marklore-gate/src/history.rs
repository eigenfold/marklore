//! Back/forward reading navigation history matching Electron's
//! `src/navigation-history.js` and `src/app.js`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{App, KeyBinding, actions};
use marklore_core::backlinks::same_path;
use marklore_core::edit::TextPath;

use crate::tabs::TabId;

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
    /// The block on top, the row of a folder's page, or the line of the source.
    pub block: usize,
    /// `block` counts lines: Source was shown.
    pub in_source: bool,
    pub offset_y: f32,
    pub caret_path: Option<TextPath>,
    pub caret_at: usize,
    pub target_id: Option<String>,
}

impl NavAnchor {
    pub fn same_place(&self, other: &Self) -> bool {
        self.block == other.block
            && self.in_source == other.in_source
            && self.caret_path == other.caret_path
            && self.caret_at == other.caret_at
            && self.target_id == other.target_id
            && (self.offset_y - other.offset_y).abs() < 0.5
    }
}

/// What an entry shows: a note or a folder's page by its path, a new note not
/// saved yet by its tab.
#[derive(Debug, Clone)]
pub enum NavTarget {
    File(PathBuf),
    Folder(PathBuf),
    Untitled(TabId),
}

impl PartialEq for NavTarget {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) | (Self::Folder(a), Self::Folder(b)) => same_path(a, b),
            (Self::Untitled(a), Self::Untitled(b)) => a == b,
            _ => false,
        }
    }
}

impl NavTarget {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(path) | Self::Folder(path) => Some(path),
            Self::Untitled(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavEntry {
    pub target: NavTarget,
    pub anchor: NavAnchor,
}

impl NavEntry {
    pub fn same_place(&self, other: &Self) -> bool {
        self.target == other.target && self.anchor.same_place(&other.anchor)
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
                if cur.target == entry.target {
                    *cur = entry;
                }
            }
        }
    }

    /// Returns whether old entries were dropped, so their watches can be released.
    pub fn visit(&mut self, entry: NavEntry, origin: Option<NavEntry>) -> bool {
        self.update(origin);
        if self.cursor >= 0 {
            if let Some(cur) = self.entries.get(self.cursor as usize) {
                if cur.same_place(&entry) {
                    return false;
                }
            }
        }
        let next_start = (self.cursor + 1).max(0) as usize;
        let dropped = next_start < self.entries.len() || next_start == self.limit;
        if next_start < self.entries.len() {
            self.entries.truncate(next_start);
        }
        self.entries.push(entry);
        if self.entries.len() > self.limit {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() as isize - 1;
        dropped
    }

    fn target(&self, direction: i32, shown: Option<&NavTarget>, current_only: bool) -> Option<usize> {
        if direction == 0 || self.entries.is_empty() {
            return None;
        }
        // With no note shown (the Start tab) back goes to the note last shown.
        let from_start = shown.is_none() && direction < 0;
        let mut i = if from_start { self.cursor } else { self.cursor + direction as isize };
        while i >= 0 && (i as usize) < self.entries.len() {
            let idx = i as usize;
            if !current_only || Some(&self.entries[idx].target) == shown {
                return Some(idx);
            }
            i += direction as isize;
        }
        None
    }

    pub fn can(&self, direction: i32, shown: Option<&NavTarget>, current_only: bool) -> bool {
        self.target(direction, shown, current_only).is_some()
    }

    pub fn destination(&self, direction: i32, shown: Option<&NavTarget>, current_only: bool) -> Option<&NavEntry> {
        self.entries.get(self.target(direction, shown, current_only)?)
    }

    pub fn go(
        &mut self,
        direction: i32,
        current: Option<NavEntry>,
        current_only: bool,
    ) -> Option<NavEntry> {
        let index = self.target(direction, current.as_ref().map(|e| &e.target), current_only)?;
        self.update(current);
        self.cursor = index as isize;
        self.entries.get(index).cloned()
    }

    /// Ends the step `go` made from `cursor`: what it led to was not shown.
    pub fn stay_at(&mut self, cursor: isize) {
        self.cursor = cursor.min(self.entries.len() as isize - 1);
    }

    pub fn remove(&mut self, target: &NavTarget) {
        self.remove_where(|t| t == target);
    }

    pub fn remove_where(&mut self, gone: impl Fn(&NavTarget) -> bool) {
        let up_to = ((self.cursor + 1).max(0) as usize).min(self.entries.len());
        let before = self.entries[..up_to]
            .iter()
            .filter(|e| !gone(&e.target))
            .count();
        self.entries.retain(|e| !gone(&e.target));
        self.cursor = before as isize - 1;
    }

    /// A new note was saved, or a folder's page became a file.
    pub fn replace(&mut self, old: &NavTarget, new: &NavTarget) {
        for entry in self.entries.iter_mut().filter(|e| e.target == *old) {
            entry.target = new.clone();
        }
    }

    /// Notes and folders were renamed or moved: `to` gives the new path.
    pub fn follow_moves(&mut self, to: impl Fn(&Path) -> Option<PathBuf>) {
        for entry in &mut self.entries {
            if let NavTarget::File(path) | NavTarget::Folder(path) = &mut entry.target
                && let Some(next) = to(path)
            {
                *path = next;
            }
        }
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.entries.iter().filter_map(|e| e.target.path()).map(Path::to_owned).collect()
    }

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

    fn id(n: u64) -> NavTarget {
        NavTarget::File(PathBuf::from(format!("n{n}.md")))
    }

    fn entry(tab: u64, block: usize, target: Option<&str>) -> NavEntry {
        NavEntry {
            target: id(tab),
            anchor: NavAnchor {
                block,
                in_source: false,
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
        assert!(!h.can(-1, Some(&id(1)), false));
        assert!(!h.can(1, Some(&id(1)), false));

        h.visit(entry(1, 0, None), None);
        assert_eq!(h.len(), 1);
        assert!(!h.can(-1, Some(&id(1)), false));

        // Duplicate consecutive visit is ignored
        h.visit(entry(1, 0, None), None);
        assert_eq!(h.len(), 1);

        // Jump to heading in same note (origin scrolled to block 2)
        h.visit(entry(1, 5, Some("h5")), Some(entry(1, 2, None)));
        assert_eq!(h.len(), 2);
        assert!(h.can(-1, Some(&id(1)), false));

        // Switch to tab 2
        h.visit(entry(2, 0, None), Some(entry(1, 5, Some("h5"))));
        assert_eq!(h.len(), 3);
        assert_eq!(h.cursor_index(), 2);

        // Back updates current and restores tab 1 at h5
        let dest = h.go(-1, Some(entry(2, 3, None)), false).unwrap();
        assert_eq!(dest.target, id(1));
        assert_eq!(dest.anchor.target_id.as_deref(), Some("h5"));
        assert!(h.can(-1, Some(&id(1)), false));
        assert!(h.can(1, Some(&id(1)), false));

        // Back again restores tab 1 at origin block 2
        let dest2 = h.go(-1, Some(dest), false).unwrap();
        assert_eq!(dest2.anchor.block, 2);
        assert!(!h.can(-1, Some(&id(1)), false));

        // Forward returns to h5, then new visit truncates future
        let fwd = h.go(1, Some(dest2), false).unwrap();
        assert_eq!(fwd.anchor.block, 5);
        h.visit(entry(3, 0, None), Some(fwd));
        assert_eq!(h.len(), 3);
        assert!(!h.can(1, Some(&id(3)), false));

        // Removing tab 1 adjusts cursor
        h.remove(&id(1));
        assert_eq!(h.len(), 1);
        assert_eq!(h.cursor_index(), 0);
        assert!(!h.can(-1, Some(&id(3)), false));
    }

    // Electron navigationScope "current": back/forward skip other notes.
    #[test]
    fn current_scope_skips_other_notes_and_limit_drops_oldest() {
        let mut h = NavigationHistory::new(200);
        h.visit(entry(1, 0, None), None);
        h.visit(entry(2, 0, None), None);
        h.visit(entry(1, 4, Some("x")), None);
        assert!(h.can(-1, Some(&id(1)), true));
        let dest = h.go(-1, Some(entry(1, 4, Some("x"))), true).unwrap();
        assert_eq!((dest.target, dest.anchor.block), (id(1), 0));
        assert_eq!(h.cursor_index(), 0);
        assert!(!h.can(-1, Some(&id(1)), true));
        assert!(h.can(1, Some(&id(1)), true));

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
        assert_eq!(h.go(-1, None, false).unwrap().target, id(1));
        assert!(!h.can(-1, Some(&id(1)), false));

        h.visit(entry(2, 0, None), None);
        assert!(!h.can(1, None, false));
        assert_eq!(h.go(-1, None, false).unwrap().target, id(2));
        assert_eq!(h.go(-1, Some(entry(2, 0, None)), false).unwrap().target, id(1));
        assert!(!h.can(-1, None, true));
    }

    // Paths are compared as Windows does; an unsaved note is known by its tab.
    #[test]
    fn entries_follow_renames_and_a_first_save() {
        let file = |path: &str| NavTarget::File(path.into());
        let at = |target: NavTarget| NavEntry { target, ..entry(1, 0, None) };
        let new_note = NavTarget::Untitled(TabId::next());
        let mut h = NavigationHistory::new(200);
        for target in [file("lib/a.md"), NavTarget::Folder("lib/sub".into()), new_note.clone(), file("lib/sub/b.md")] {
            h.visit(at(target), None);
        }
        assert_eq!(file("LIB/A.md"), file("lib/a.md"));
        assert_ne!(NavTarget::Untitled(TabId::next()), new_note);

        h.replace(&new_note, &file("lib/new.md"));
        h.follow_moves(|path| path.strip_prefix("lib/sub").ok().map(|rest| Path::new("lib/other").join(rest)));
        let mut seen = vec![h.paths().pop().unwrap()];
        let mut shown = at(file("lib/other/b.md"));
        while let Some(entry) = h.go(-1, Some(shown.clone()), false) {
            seen.push(entry.target.path().unwrap().to_owned());
            shown = entry;
        }
        let expected = ["lib/other/b.md", "lib/new.md", "lib/other/", "lib/a.md"].map(PathBuf::from);
        assert_eq!(seen, expected);
    }

    // What cannot be shown any more is passed over in either direction.
    #[test]
    fn a_step_not_made_leaves_the_place_and_the_missing_note_goes() {
        let mut h = NavigationHistory::new(200);
        for n in [1, 2, 3] {
            h.visit(entry(n, 0, None), None);
        }
        let from = h.cursor_index();
        assert_eq!(h.go(-1, Some(entry(3, 0, None)), false).unwrap().target, id(2));
        h.stay_at(from);
        h.remove(&id(2));
        assert_eq!(h.cursor_index(), 1);
        assert_eq!(h.go(-1, Some(entry(3, 0, None)), false).unwrap().target, id(1));
        assert_eq!(h.go(1, Some(entry(1, 0, None)), false).unwrap().target, id(3));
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
