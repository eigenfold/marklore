//! Window-resize live mode coordination between `Shell` and `Editor`.
use gpui::{Context, Entity, Pixels, Size, Task, WeakEntity};

use crate::editor::Editor;

pub(crate) struct WindowResizeState {
    last_size: Size<Pixels>,
    active: bool,
    editor: Option<WeakEntity<Editor>>,
    settle_task: Option<Task<()>>,
}

impl WindowResizeState {
    pub(crate) fn new(last_size: Size<Pixels>) -> Self {
        Self {
            last_size,
            active: false,
            editor: None,
            settle_task: None,
        }
    }

    pub(crate) fn sync<S: 'static>(
        &mut self,
        vp_size: Size<Pixels>,
        active_ed: Option<&Entity<Editor>>,
        split_resizing: bool,
        cx: &mut Context<S>,
        on_settle: impl FnOnce(&mut S, &mut Context<S>) + 'static,
    ) {
        let resized = (f32::from(vp_size.width) - f32::from(self.last_size.width)).abs() > 0.5
            || (f32::from(vp_size.height) - f32::from(self.last_size.height)).abs() > 0.5;
        if resized {
            self.last_size = vp_size;
            self.active = true;
            crate::diagram_view::set_defer_raster(true);
            let mut on_settle = Some(on_settle);
            self.settle_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(crate::shell_style::motion::RESIZE_SETTLE)
                    .await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(cb) = on_settle.take() {
                        cb(s, cx);
                    }
                });
            }));
        }
        if !self.active {
            return;
        }
        let active_id = active_ed.map(Entity::entity_id);
        if let Some(prev_weak) = self.editor.take()
            && prev_weak.entity_id() != active_id.unwrap_or(prev_weak.entity_id())
        {
            let clear_live = !split_resizing;
            let _ = prev_weak.update(cx, |e, cx| e.settle_window_resize(clear_live, cx));
        }
        if let Some(ed) = active_ed {
            self.editor = Some(ed.downgrade());
            if !ed.read(cx).modes.window_live_resize.get() {
                ed.read(cx).set_window_live_resize(true, cx);
            }
        }
    }

    pub(crate) fn finish(
        &mut self,
        active_ed: Option<&Entity<Editor>>,
        split_resizing: bool,
        cx: &mut gpui::App,
    ) {
        self.active = false;
        self.settle_task = None;
        crate::diagram_view::set_defer_raster(false);
        let clear_live = !split_resizing;
        let tracked = self.editor.take().and_then(|w| w.upgrade());
        if let Some(ed) = tracked {
            ed.update(cx, |e, cx| e.settle_window_resize(clear_live, cx));
            if let Some(cur) = active_ed
                && cur.entity_id() != ed.entity_id()
            {
                cur.update(cx, |e, cx| e.settle_window_resize(clear_live, cx));
            }
        } else if let Some(cur) = active_ed {
            cur.update(cx, |e, cx| e.settle_window_resize(clear_live, cx));
        }
    }
}

pub(crate) fn split_preview_width(editor_w: f32, split_pct: f32) -> f32 {
    let divider = crate::shell_style::layout::SPLIT_DIVIDER_W;
    let left_w = ((editor_w * (split_pct / 100.0)).min((editor_w - divider).max(0.0))).max(0.0);
    (editor_w - left_w - divider).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::split_preview_width;

    #[test]
    fn split_preview_width_subtracts_left_pane_and_divider() {
        let div_w = crate::shell_style::layout::SPLIT_DIVIDER_W;
        let w = split_preview_width(1000.0, 40.0);
        assert!((w - (600.0 - div_w)).abs() < 1e-4);
        assert_eq!(split_preview_width(0.0, 50.0), 0.0);
    }

    #[test]
    fn fluid_note_size_stays_pinned_below_1366_and_scales_above() {
        use crate::settings::{Typeface, note_size_px};
        assert_eq!(note_size_px(Typeface::Yahei, 100, 1097.0), 18.0);
        assert_eq!(note_size_px(Typeface::Yahei, 100, 1280.0), 18.0);
        let at_1600 = note_size_px(Typeface::Yahei, 100, 1600.0);
        assert!(at_1600 > 18.0 && at_1600 < 18.0 * 1.09);
        assert!((note_size_px(Typeface::Yahei, 100, 1800.0) - 18.0 * (1.0 + 0.09 * (1800.0 - 1366.0) / (1920.0 - 1366.0))).abs() < 1e-4);
    }
}
