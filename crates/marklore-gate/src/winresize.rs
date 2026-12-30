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

    pub(crate) fn is_active(&self) -> bool {
        self.active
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

    #[cfg(feature = "shot")]
    #[test]
    fn body_size_stays_independent_of_window_width_and_typeface() {
        use crate::settings::Typeface;
        let dir = std::env::temp_dir().join(format!("marklore-size-width-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.md");
        std::fs::write(&path, "# A\n\nText.\n").unwrap();
        let chosen: u16 = 23;
        let mut s = crate::settings::current();
        s.body_size = chosen;
        s.typeface = Typeface::Yahei;
        crate::settings::set(s.clone());
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&s);
        let settings = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path), Default::default(), style, "test-width", chosen, settings, w, cx)
        });
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        for tf in [Typeface::Yahei, Typeface::Serif, Typeface::SerifLiterata, Typeface::Kai] {
            let mut next = s.clone();
            next.typeface = tf;
            vcx.update(|w, cx| {
                shell.update(cx, |sh, cx| sh.apply_settings(next, w, cx));
            });
            for width in [1000.0, 2560.0] {
                vcx.simulate_resize(gpui::size(gpui::px(width), gpui::px(800.0)));
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                vcx.executor().advance_clock(crate::shell_style::motion::RESIZE_SETTLE);
                vcx.run_until_parked();
                vcx.update(|w, cx| w.draw(cx).clear(cx));
                let (body, size) = vcx.update(|_, cx| (ed.read(cx).body_size, f32::from(ed.read(cx).style.size)));
                assert_eq!((body, size), (chosen, f32::from(chosen)), "{tf:?} at {width}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
