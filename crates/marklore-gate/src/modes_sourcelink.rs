//! What the editor keeps about its Source view beyond the text: how long
//! the last Source → tree sync took, which paces the split pane's sync, and
//! the style and insets the split pane hands to the view for its next paint.
//!
//! Only `ModeState`/`Editor` methods in modes.rs touch it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crate::shell_style::motion::{SPLIT_SYNC_CAP_MIN_MS, SPLIT_SYNC_FAST_MS, SPLIT_SYNC_SLOW_MS};

/// Style, top inset and toolbar cover the Source view paints with.
pub(crate) type SourceLayout = (crate::textblock::TextStyle, gpui::Pixels, gpui::Pixels);

#[derive(Default)]
pub(crate) struct SourcePaneLink {
    sync_cost_ms: f32,
    layout: RefCell<Option<SourceLayout>>,
}

impl SourcePaneLink {
    /// A Source → tree sync took `ms`.
    pub(super) fn record_sync_cost(&mut self, ms: f32) {
        self.sync_cost_ms = ms;
    }

    /// How long the split pane waits before the tree follows typing that
    /// started at `pending_since` (`None`: starts `now`): at most three times
    /// the last sync's cost (and no less than the minimum cap) after the first
    /// pending edit, and never longer than the fast or, after a slow sync,
    /// the slow wait.
    pub(super) fn split_sync_delay(&self, pending_since: Option<Instant>, now: Instant) -> Duration {
        let since = pending_since.unwrap_or(now);
        let cost = self.sync_cost_ms;
        let cap_ms = (cost * 3.0).round().max(SPLIT_SYNC_CAP_MIN_MS as f32) as u64;
        let ceiling = since + Duration::from_millis(cap_ms);
        let max_wait = Duration::from_millis(if cost > 100.0 { SPLIT_SYNC_SLOW_MS } else { SPLIT_SYNC_FAST_MS });
        ceiling.saturating_duration_since(now).min(max_wait)
    }

    pub(super) fn hand_layout(&self, layout: SourceLayout) {
        *self.layout.borrow_mut() = Some(layout);
    }

    pub(super) fn take_layout(&self) -> Option<SourceLayout> {
        self.layout.borrow_mut().take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn fresh_link_waits_the_fast_wait() {
        let l = SourcePaneLink::default();
        let now = Instant::now();
        assert_eq!(l.split_sync_delay(None, now), ms(SPLIT_SYNC_FAST_MS));
    }

    #[test]
    fn slow_sync_waits_longer_but_never_past_the_cap() {
        let mut l = SourcePaneLink::default();
        l.record_sync_cost(120.0);
        let now = Instant::now();
        assert_eq!(l.split_sync_delay(None, now), ms(SPLIT_SYNC_SLOW_MS));
        // Typing pending for 300 ms of a 360 ms cap: 60 ms left.
        let since = now.checked_sub(ms(300)).unwrap();
        assert_eq!(l.split_sync_delay(Some(since), now), ms(60));
    }

    #[test]
    fn pending_past_the_cap_syncs_at_once() {
        let l = SourcePaneLink::default();
        let now = Instant::now();
        let since = now.checked_sub(ms(SPLIT_SYNC_CAP_MIN_MS + 5)).unwrap();
        assert_eq!(l.split_sync_delay(Some(since), now), Duration::ZERO);
    }
}
