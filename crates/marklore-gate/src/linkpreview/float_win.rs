//! Pure geometry, drag/resize state, history stack, and quote/link formatting
//! for the pinned floating link preview window (zero GPUI widgets).

use std::path::{Path, PathBuf};

use marklore_core::backlinks::{encode_link_path, same_path};
use marklore_core::ctxanchor::relative_path;
use marklore_core::model::{Inline, Marks};
use marklore_core::treeops;
use marklore_core::write::write_inlines;

use crate::shell_style::layout::{
    PEEK_WIN_DEFAULT_H, PEEK_WIN_DEFAULT_W, PEEK_WIN_DOCK_GAP, PEEK_WIN_MARGIN, PEEK_WIN_MAX_W,
    PEEK_WIN_MIN_H, PEEK_WIN_MIN_W, PEEK_WIN_SNAP_PX,
};

use super::PeekLocation;

pub(crate) const PEEK_HISTORY_CAP: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl FloatRect {
    pub(crate) const fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self { left, top, width, height }
    }

    pub(crate) fn right(self) -> f32 {
        self.left + self.width
    }

    pub(crate) fn bottom(self) -> f32 {
        self.top + self.height
    }

    pub(crate) fn approx_eq(self, other: Self) -> bool {
        (self.left - other.left).abs() < 1.0
            && (self.top - other.top).abs() < 1.0
            && (self.width - other.width).abs() < 1.0
            && (self.height - other.height).abs() < 1.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizeEdge {
    N,
    S,
    E,
    W,
    Nw,
    Ne,
    Sw,
    Se,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SnapGuides {
    pub left_dock_right: Option<f32>,
    pub right_dock_left: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PinnedSessionRect {
    pub preferred: FloatRect,
    pub snap_right: bool,
    pub snap_bottom: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragKind {
    Move,
    Resize(ResizeEdge),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DragSession {
    pub kind: DragKind,
    pub start_x: f32,
    pub start_y: f32,
    pub origin: FloatRect,
    pub activated: bool,
}

fn size_limits(vw: f32, vh: f32) -> (f32, f32, f32, f32) {
    let top_min = crate::shell_style::ui_scale().peek_win_top_min;
    let avail_w = (vw - 2.0 * PEEK_WIN_MARGIN).max(160.0);
    let max_w = PEEK_WIN_MAX_W.min(avail_w);
    let min_w = PEEK_WIN_MIN_W.min(max_w);
    let avail_h = (vh - top_min - PEEK_WIN_MARGIN).max(120.0);
    let max_h = avail_h;
    let min_h = PEEK_WIN_MIN_H.min(max_h);
    (min_w, max_w, min_h, max_h)
}

/// First-pin side placement: docks cleanly to the clear right edge (`420x540`
/// clamped), clearing the Edit floating toolbar when active.
pub(crate) fn default_pinned_rect(
    vw: f32,
    vh: f32,
    edit_toolbar: bool,
    guides: SnapGuides,
) -> FloatRect {
    let ui = crate::shell_style::ui_scale();
    let (min_w, max_w, min_h, max_h) = size_limits(vw, vh);
    let top_pref = if edit_toolbar { ui.peek_win_top_edit } else { ui.peek_win_top_default };
    let w = PEEK_WIN_DEFAULT_W.clamp(min_w, max_w);
    let avail_h_from_top = (vh - top_pref - PEEK_WIN_MARGIN).max(min_h);
    let h = PEEK_WIN_DEFAULT_H.min(avail_h_from_top).clamp(min_h, max_h);
    let right_limit = guides
        .right_dock_left
        .map(|dock_x| dock_x - PEEK_WIN_DOCK_GAP)
        .filter(|&r| r - w >= PEEK_WIN_MARGIN)
        .unwrap_or(vw - PEEK_WIN_MARGIN);
    let max_left = (vw - w - PEEK_WIN_MARGIN).max(PEEK_WIN_MARGIN);
    let left = (right_limit - w).clamp(PEEK_WIN_MARGIN, max_left);
    let max_top = (vh - h - PEEK_WIN_MARGIN).max(ui.peek_win_top_min);
    let top = top_pref.clamp(ui.peek_win_top_min, max_top);
    FloatRect::new(left, top, w, h)
}

/// Clamps `rect` inside `[12, vw - 12] x [top_min, vh - 12]` without mutating the
/// caller's stored preferred rect. Right/bottom-snapped windows keep their
/// viewport margin as the main window resizes.
pub(crate) fn clamp_to_viewport(
    rect: FloatRect,
    vw: f32,
    vh: f32,
    snap_right: bool,
    snap_bottom: bool,
) -> FloatRect {
    let top_min = crate::shell_style::ui_scale().peek_win_top_min;
    let (min_w, max_w, min_h, max_h) = size_limits(vw, vh);
    let w = rect.width.clamp(min_w, max_w);
    let h = rect.height.clamp(min_h, max_h);
    let max_left = (vw - w - PEEK_WIN_MARGIN).max(PEEK_WIN_MARGIN);
    let max_top = (vh - h - PEEK_WIN_MARGIN).max(top_min);
    let left = if snap_right {
        max_left
    } else {
        rect.left.clamp(PEEK_WIN_MARGIN, max_left)
    };
    let top = if snap_bottom {
        max_top
    } else {
        rect.top.clamp(top_min, max_top)
    };
    FloatRect::new(left, top, w, h)
}

/// Magnetic edge snapping (`12 px` threshold) to viewport margins and open
/// docked sidebar/outline borders. Bypassed when `Alt` is held.
pub(crate) fn snap_to_edges(
    rect: FloatRect,
    vw: f32,
    vh: f32,
    guides: SnapGuides,
    bypass: bool,
) -> (FloatRect, bool, bool) {
    let top_min = crate::shell_style::ui_scale().peek_win_top_min;
    let clamped = clamp_to_viewport(rect, vw, vh, false, false);
    if bypass {
        return (clamped, false, false);
    }
    let mut left = clamped.left;
    let mut top = clamped.top;
    let w = clamped.width;
    let h = clamped.height;
    let max_left = (vw - w - PEEK_WIN_MARGIN).max(PEEK_WIN_MARGIN);
    let max_top = (vh - h - PEEK_WIN_MARGIN).max(top_min);

    let mut snap_right = false;
    if (left - PEEK_WIN_MARGIN).abs() <= PEEK_WIN_SNAP_PX {
        left = PEEK_WIN_MARGIN;
    } else if (max_left - left).abs() <= PEEK_WIN_SNAP_PX {
        left = max_left;
        snap_right = true;
    } else if let Some(ld) = guides.left_dock_right
        && (left - (ld + PEEK_WIN_DOCK_GAP)).abs() <= PEEK_WIN_SNAP_PX
    {
        left = (ld + PEEK_WIN_DOCK_GAP).clamp(PEEK_WIN_MARGIN, max_left);
    } else if let Some(rd) = guides.right_dock_left
        && ((left + w) - (rd - PEEK_WIN_DOCK_GAP)).abs() <= PEEK_WIN_SNAP_PX
    {
        left = (rd - PEEK_WIN_DOCK_GAP - w).clamp(PEEK_WIN_MARGIN, max_left);
    }

    let mut snap_bottom = false;
    if (top - top_min).abs() <= PEEK_WIN_SNAP_PX {
        top = top_min;
    } else if (max_top - top).abs() <= PEEK_WIN_SNAP_PX {
        top = max_top;
        snap_bottom = true;
    }

    (FloatRect::new(left, top, w, h), snap_right, snap_bottom)
}

pub(crate) fn apply_drag(
    origin: FloatRect,
    dx: f32,
    dy: f32,
    vw: f32,
    vh: f32,
    guides: SnapGuides,
    bypass_snap: bool,
) -> (FloatRect, bool, bool) {
    let moved = FloatRect::new(origin.left + dx, origin.top + dy, origin.width, origin.height);
    snap_to_edges(moved, vw, vh, guides, bypass_snap)
}

pub(crate) fn apply_resize(
    origin: FloatRect,
    edge: ResizeEdge,
    dx: f32,
    dy: f32,
    vw: f32,
    vh: f32,
) -> FloatRect {
    let top_min = crate::shell_style::ui_scale().peek_win_top_min;
    let (min_w, max_w, min_h, max_h) = size_limits(vw, vh);
    let max_right = (vw - PEEK_WIN_MARGIN).max(PEEK_WIN_MARGIN + min_w);
    let max_bottom = (vh - PEEK_WIN_MARGIN).max(top_min + min_h);

    let moves_w = matches!(edge, ResizeEdge::W | ResizeEdge::Nw | ResizeEdge::Sw);
    let moves_e = matches!(edge, ResizeEdge::E | ResizeEdge::Ne | ResizeEdge::Se);
    let moves_n = matches!(edge, ResizeEdge::N | ResizeEdge::Nw | ResizeEdge::Ne);
    let moves_s = matches!(edge, ResizeEdge::S | ResizeEdge::Sw | ResizeEdge::Se);

    let (left, width) = if moves_w {
        let fixed_right = origin.right().min(max_right);
        let max_avail_w = (fixed_right - PEEK_WIN_MARGIN).max(min_w).min(max_w);
        let new_w = (origin.width - dx).clamp(min_w, max_avail_w);
        (fixed_right - new_w, new_w)
    } else if moves_e {
        let fixed_left = origin.left.max(PEEK_WIN_MARGIN);
        let max_avail_w = (max_right - fixed_left).max(min_w).min(max_w);
        let new_w = (origin.width + dx).clamp(min_w, max_avail_w);
        (fixed_left, new_w)
    } else {
        (origin.left, origin.width)
    };

    let (top, height) = if moves_n {
        let fixed_bottom = origin.bottom().min(max_bottom);
        let max_avail_h = (fixed_bottom - top_min).max(min_h).min(max_h);
        let new_h = (origin.height - dy).clamp(min_h, max_avail_h);
        (fixed_bottom - new_h, new_h)
    } else if moves_s {
        let fixed_top = origin.top.max(top_min);
        let max_avail_h = (max_bottom - fixed_top).max(min_h).min(max_h);
        let new_h = (origin.height + dy).clamp(min_h, max_avail_h);
        (fixed_top, new_h)
    } else {
        (origin.top, origin.height)
    };

    clamp_to_viewport(FloatRect::new(left, top, width, height), vw, vh, false, false)
}

pub(crate) fn nudge_move(rect: FloatRect, dx: f32, dy: f32, vw: f32, vh: f32) -> FloatRect {
    let moved = FloatRect::new(rect.left + dx, rect.top + dy, rect.width, rect.height);
    clamp_to_viewport(moved, vw, vh, false, false)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PeekHistoryEntry {
    pub path: PathBuf,
    pub location: PeekLocation,
    pub scroll_item: usize,
    pub scroll_offset: f32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PeekHistory {
    back: Vec<PeekHistoryEntry>,
    forward: Vec<PeekHistoryEntry>,
}

impl PeekHistory {
    pub(crate) fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn back_len(&self) -> usize {
        self.back.len()
    }

    pub(crate) fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }

    pub(crate) fn push(&mut self, entry: PeekHistoryEntry) {
        self.forward.clear();
        self.back.push(entry);
        if self.back.len() > PEEK_HISTORY_CAP {
            let excess = self.back.len() - PEEK_HISTORY_CAP;
            self.back.drain(0..excess);
        }
    }

    pub(crate) fn go_back(&mut self, current: PeekHistoryEntry) -> Option<PeekHistoryEntry> {
        let prev = self.back.pop()?;
        self.forward.push(current);
        if self.forward.len() > PEEK_HISTORY_CAP {
            let excess = self.forward.len() - PEEK_HISTORY_CAP;
            self.forward.drain(0..excess);
        }
        Some(prev)
    }

    pub(crate) fn go_forward(&mut self, current: PeekHistoryEntry) -> Option<PeekHistoryEntry> {
        let next = self.forward.pop()?;
        self.back.push(current);
        if self.back.len() > PEEK_HISTORY_CAP {
            let excess = self.back.len() - PEEK_HISTORY_CAP;
            self.back.drain(0..excess);
        }
        Some(next)
    }

    pub(crate) fn follow_moves(&mut self, moves: &[(String, String)], twins: &treeops::CaseTwins) {
        for entry in self.back.iter_mut().chain(self.forward.iter_mut()) {
            let old_s = entry.path.to_string_lossy().into_owned();
            let next_s = twins.moved_path(&old_s, moves);
            if next_s != old_s {
                entry.path = PathBuf::from(next_s);
            }
        }
    }
}

/// Computes a relative Markdown link href from `from_note` (if saved) to
/// `target_note` using `marklore_core` path helpers, never emitting raw drive paths.
pub(crate) fn relative_markdown_href(
    from_note: Option<&Path>,
    target_note: &Path,
    anchor: Option<&str>,
) -> String {
    let hash = anchor
        .filter(|a| !a.is_empty())
        .map(|a| format!("#{a}"))
        .unwrap_or_default();
    if let Some(cur) = from_note
        && !cur.as_os_str().is_empty()
    {
        if same_path(cur, target_note) {
            if !hash.is_empty() {
                return hash;
            }
            let file = target_note
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return encode_link_path(&file);
        }
        if let Some(folder) = cur.parent() {
            let folder_s = folder.to_string_lossy();
            let target_s = target_note.to_string_lossy();
            if let Some(rel) = relative_path(&folder_s, &target_s) {
                return format!("{}{hash}", encode_link_path(&rel));
            }
        }
    }
    let file = target_note
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{}{hash}", encode_link_path(&file))
}

/// Formats `selected` as a Markdown blockquote followed by a link to its source
/// note formatted via `marklore_core::write::write_inlines`.
pub(crate) fn format_quote_with_source(selected: &str, title: &str, href: &str) -> String {
    let mut out = String::new();
    for (i, line) in selected.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.is_empty() {
            out.push('>');
        } else {
            out.push_str("> ");
            out.push_str(line);
        }
    }
    if !href.is_empty() {
        let label = if title.trim().is_empty() { href } else { title.trim() };
        let link = write_inlines(
            &[Inline::Link {
                children: vec![Inline::Text {
                    text: label.to_string(),
                    marks: Marks::default(),
                }],
                dest: href.to_string(),
                title: String::new(),
                ref_label: None,
            }],
            true,
        );
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&link);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pinned_rect_clears_topbar_and_edit_toolbar() {
        let read_r = default_pinned_rect(1280.0, 800.0, false, SnapGuides::default());
        assert_eq!(read_r, FloatRect::new(1280.0 - 420.0 - 12.0, 52.0, 420.0, 540.0));

        let edit_r = default_pinned_rect(1280.0, 800.0, true, SnapGuides::default());
        assert_eq!(edit_r.top, crate::shell_style::ui_scale_for(12).peek_win_top_edit);
        assert_eq!(edit_r.left, 1280.0 - 420.0 - 12.0);

        let docked_r = default_pinned_rect(
            1280.0,
            800.0,
            false,
            SnapGuides { left_dock_right: None, right_dock_left: Some(1056.0) },
        );
        assert_eq!(docked_r.right(), 1056.0 - PEEK_WIN_DOCK_GAP);
    }

    #[test]
    fn clamp_to_viewport_handles_narrow_and_preserves_right_snap() {
        let pref = FloatRect::new(848.0, 52.0, 420.0, 540.0);
        let narrow = clamp_to_viewport(pref, 720.0, 700.0, true, false);
        assert_eq!(narrow.width, 420.0);
        assert_eq!(narrow.right(), 720.0 - 12.0);
        assert!(narrow.top >= crate::shell_style::ui_scale_for(12).peek_win_top_min);
        assert!(narrow.bottom() <= 700.0 - 12.0);

        let tiny = clamp_to_viewport(FloatRect::new(10.0, 10.0, 900.0, 900.0), 360.0, 320.0, false, false);
        assert_eq!(tiny.left, 12.0);
        assert_eq!(tiny.top, 48.0);
        assert_eq!(tiny.width, 336.0);
        assert_eq!(tiny.height, 260.0);

        // Expanding back from preferred restores original size cleanly.
        let wide = clamp_to_viewport(pref, 1280.0, 800.0, true, false);
        assert_eq!(wide, pref);
    }

    #[test]
    fn snap_to_edges_snaps_viewport_and_dock_and_respects_alt_bypass() {
        let guides = SnapGuides { left_dock_right: Some(224.0), right_dock_left: Some(1056.0) };
        let (r_right, sr, sb) = snap_to_edges(FloatRect::new(840.0, 54.0, 420.0, 500.0), 1280.0, 800.0, guides, false);
        assert!(sr);
        assert!(!sb);
        assert_eq!(r_right.right(), 1268.0);
        assert_eq!(r_right.top, 48.0);

        let (r_dock, sr2, _) = snap_to_edges(FloatRect::new(228.0, 100.0, 400.0, 400.0), 1280.0, 800.0, guides, false);
        assert!(!sr2);
        assert_eq!(r_dock.left, 232.0);

        let (r_bypass, sr3, sb3) = snap_to_edges(FloatRect::new(840.0, 54.0, 420.0, 500.0), 1280.0, 800.0, guides, true);
        assert!(!sr3 && !sb3);
        assert_eq!(r_bypass.left, 840.0);
        assert_eq!(r_bypass.top, 54.0);
    }

    #[test]
    fn apply_resize_all_eight_directions_respect_min_max_and_anchors() {
        let orig = FloatRect::new(500.0, 150.0, 400.0, 400.0);
        // Dragging W shrinks from left while keeping right edge pinned at 900.
        let w = apply_resize(orig, ResizeEdge::W, 200.0, 0.0, 1280.0, 800.0);
        assert_eq!(w.width, PEEK_WIN_MIN_W);
        assert_eq!(w.right(), 900.0);

        // Dragging N grows up, clamped at top = 48 while keeping bottom pinned at 550.
        let n = apply_resize(orig, ResizeEdge::N, 0.0, -300.0, 1280.0, 800.0);
        assert_eq!(n.top, crate::shell_style::ui_scale_for(12).peek_win_top_min);
        assert_eq!(n.bottom(), 550.0);

        // Dragging SE grows right/down clamped to viewport & MAX_W.
        let se = apply_resize(orig, ResizeEdge::Se, 600.0, 500.0, 1280.0, 800.0);
        assert_eq!(se.left, 500.0);
        assert_eq!(se.top, 150.0);
        assert_eq!(se.right(), 1268.0);
        assert_eq!(se.bottom(), 788.0);

        // Dragging NW respects both anchors.
        let nw = apply_resize(orig, ResizeEdge::Nw, -40.0, -30.0, 1280.0, 800.0);
        assert_eq!(nw.right(), 900.0);
        assert_eq!(nw.bottom(), 550.0);
        assert_eq!(nw.width, 440.0);
        assert_eq!(nw.height, 430.0);

        // Dragging E, S, NE, SW also keep opposite edges anchored and clamp cleanly.
        let e = apply_resize(orig, ResizeEdge::E, -200.0, 0.0, 1280.0, 800.0);
        assert_eq!(e.left, 500.0);
        assert_eq!(e.width, PEEK_WIN_MIN_W);

        let s = apply_resize(orig, ResizeEdge::S, 0.0, -300.0, 1280.0, 800.0);
        assert_eq!(s.top, 150.0);
        assert_eq!(s.height, PEEK_WIN_MIN_H);

        let ne = apply_resize(orig, ResizeEdge::Ne, 60.0, -40.0, 1280.0, 800.0);
        assert_eq!(ne.left, 500.0);
        assert_eq!(ne.bottom(), 550.0);
        assert_eq!(ne.width, 460.0);
        assert_eq!(ne.height, 440.0);

        let sw = apply_resize(orig, ResizeEdge::Sw, 40.0, 50.0, 1280.0, 800.0);
        assert_eq!(sw.right(), 900.0);
        assert_eq!(sw.top, 150.0);
        assert_eq!(sw.width, 360.0);
        assert_eq!(sw.height, 450.0);

        // Keyboard nudge clamps cleanly to viewport margins.
        let nudged = nudge_move(FloatRect::new(20.0, 56.0, 400.0, 300.0), -24.0, -24.0, 1280.0, 800.0);
        assert_eq!(nudged.left, PEEK_WIN_MARGIN);
        assert_eq!(nudged.top, crate::shell_style::ui_scale_for(12).peek_win_top_min);
    }

    #[test]
    fn history_stack_caps_navigates_and_follows_moves() {
        let mut h = PeekHistory::default();
        for i in 0..20 {
            h.push(PeekHistoryEntry {
                path: PathBuf::from(format!("/lib/n{i}.md")),
                location: PeekLocation::Top,
                scroll_item: i,
                scroll_offset: 0.0,
            });
        }
        assert_eq!(h.back_len(), PEEK_HISTORY_CAP);
        let cur = PeekHistoryEntry {
            path: PathBuf::from("/lib/cur.md"),
            location: PeekLocation::Top,
            scroll_item: 99,
            scroll_offset: 12.0,
        };
        let prev = h.go_back(cur.clone()).unwrap();
        assert_eq!(prev.path, PathBuf::from("/lib/n19.md"));
        assert!(h.can_go_forward());
        h.follow_moves(&[("/lib/cur.md".into(), "/lib/sub/renamed.md".into())], &treeops::CaseTwins::read::<&Path>([]));
        let fwd = h.go_forward(prev).unwrap();
        assert_eq!(fwd.path, PathBuf::from("/lib/sub/renamed.md"));
    }

    #[test]
    fn quote_and_relative_href_use_core_helpers() {
        let href = relative_markdown_href(
            Some(Path::new("/lib/notes/a.md")),
            Path::new("/lib/ref/foo bar.md"),
            Some("sec-1"),
        );
        assert_eq!(href, "../ref/foo%20bar.md#sec-1");

        let same_href = relative_markdown_href(
            Some(Path::new("/lib/notes/a.md")),
            Path::new("/lib/notes/a.md"),
            Some("def"),
        );
        assert_eq!(same_href, "#def");

        let q = format_quote_with_source("第一段\n\n第二段", "傅里叶[定义]", "../ref/fourier.md");
        assert_eq!(q, "> 第一段\n>\n> 第二段\n\n[傅里叶\\[定义\\]](../ref/fourier.md)");
    }
}
