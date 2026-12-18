//! Outline jump stepping: where an outline click lands and how each frame
//! corrects it (pure functions, shared by the editor and the index view).

use gpui::{px, Pixels};
use marklore_core::edit::TextPath;

pub(crate) const OUTLINE_TOP_OFFSET: f32 = 32.0;
const OUTLINE_TOLERANCE: f32 = 4.0;
const OUTLINE_MAX_SETTLE_STEPS: u8 = 12;

#[derive(Clone, Debug)]
pub(crate) struct OutlineJump {
    pub(crate) path: TextPath,
    pub(crate) smooth_gen: u64,
    pub(crate) tries: u8,
    pub(crate) last_adjust_top: Option<gpui::ListOffset>,
    pub(crate) repainted_once: bool,
}

impl OutlineJump {
    pub(crate) fn new(path: TextPath, smooth_gen: u64) -> Self {
        Self {
            path,
            smooth_gen,
            tries: OUTLINE_MAX_SETTLE_STEPS,
            last_adjust_top: None,
            repainted_once: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OutlineStep {
    Wait,
    Done,
    Adjust(f32),
    Repaint,
    ScrollToBlock,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn outline_initial_delta(
    unfolded: bool,
    top_level: bool,
    painted_y: Option<f32>,
    span: Option<(f32, f32)>,
    space_above: f32,
    view_top: f32,
    est_offset: f32,
    est_content: f32,
    block: usize,
    block_count: usize,
) -> (f32, bool) {
    if !unfolded {
        if top_level {
            if let Some((top_y, _)) = span {
                return (top_y - view_top + space_above - OUTLINE_TOP_OFFSET, true);
            }
            if let Some(y) = painted_y {
                return (y - view_top - OUTLINE_TOP_OFFSET, true);
            }
        } else if let Some(y) = painted_y {
            // Only trust `painted` when it agrees with the live block span
            // (wheel scrolling on gpui-fast's layer can leave `painted` stale).
            if span.is_some_and(|(top_y, h)| y >= top_y - 2.0 && y <= top_y + h + 2.0) {
                return (y - view_top - OUTLINE_TOP_OFFSET, true);
            }
        }
    }
    if let Some((top_y, _)) = span {
        let sa = if top_level { space_above } else { 0.0 };
        (top_y - view_top + sa - OUTLINE_TOP_OFFSET, false)
    } else {
        let n = block_count.max(1) as f32;
        let est_y = est_content * (block as f32 / n);
        (est_y - est_offset - OUTLINE_TOP_OFFSET, false)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_outline_step(
    target: &OutlineJump,
    smooth_gen: u64,
    animating: bool,
    painted_y: Option<f32>,
    block_overlaps_view: bool,
    view_top: f32,
    current_top: gpui::ListOffset,
    at_bottom: bool,
) -> OutlineStep {
    if smooth_gen != target.smooth_gen {
        return OutlineStep::Done;
    }
    if animating {
        return OutlineStep::Wait;
    }
    if let Some(y) = painted_y {
        let delta = y - view_top - OUTLINE_TOP_OFFSET;
        if delta.abs() <= OUTLINE_TOLERANCE {
            return OutlineStep::Done;
        }
        let at_top = current_top.item_ix == 0 && f32::from(current_top.offset_in_item) <= 0.5;
        if (delta < 0.0 && at_top) || (delta > 0.0 && at_bottom) {
            return OutlineStep::Done;
        }
        if target.last_adjust_top == Some(current_top) || target.tries == 0 {
            return OutlineStep::Done;
        }
        return OutlineStep::Adjust(delta);
    }
    if target.tries == 0 {
        return OutlineStep::Done;
    }
    if block_overlaps_view && !target.repainted_once {
        OutlineStep::Repaint
    } else {
        OutlineStep::ScrollToBlock
    }
}

pub(crate) fn outline_block_offset(top_level: bool, space_above: f32, inset: Pixels) -> Pixels {
    if top_level {
        (px(space_above) - inset).max(px(0.0))
    } else {
        px(0.0)
    }
}

pub(crate) fn walk_back_offset(
    current_top: gpui::ListOffset,
    need: Pixels,
    mut item_height: impl FnMut(usize) -> Option<Pixels>,
) -> gpui::ListOffset {
    if need <= px(0.0) {
        return current_top;
    }
    if need <= current_top.offset_in_item {
        return gpui::ListOffset {
            item_ix: current_top.item_ix,
            offset_in_item: current_top.offset_in_item - need,
        };
    }
    let mut rem = need - current_top.offset_in_item;
    let mut ix = current_top.item_ix;
    while ix > 0 {
        ix -= 1;
        let Some(h) = item_height(ix) else {
            return gpui::ListOffset {
                item_ix: ix,
                offset_in_item: px(0.0),
            };
        };
        if h >= rem {
            return gpui::ListOffset {
                item_ix: ix,
                offset_in_item: h - rem,
            };
        }
        rem -= h;
    }
    gpui::ListOffset {
        item_ix: 0,
        offset_in_item: px(0.0),
    }
}
