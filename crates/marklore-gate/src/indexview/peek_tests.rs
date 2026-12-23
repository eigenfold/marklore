//! Previews of the notes an index page lists, opened with Ctrl held (#T276).
#[cfg(test)]
mod suite {
    use std::path::PathBuf;
    use std::time::Duration;

    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px, size};

    use crate::shell::Shell;
    use crate::shell_style::motion;

    use super::super::{IndexSlot, actions};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ctrl_over_a_listed_note_previews_it_and_keeps_its_row_lit() {
        let dir = TempDir(std::env::temp_dir().join(format!("marklore-index-peek-{}", std::process::id())));
        let folder = dir.0.join("Vault");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["a.md", "b.md", "extra.md"] {
            std::fs::write(folder.join(name), "# Note\n\ntext\n").unwrap();
        }
        let folder = folder.canonicalize().unwrap_or(folder);
        let index = folder.join("_目录.md");
        std::fs::write(&index, "# Vault\n\n- [A](a.md)\n- [B](b.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current(), 1280.0);
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(index), Default::default(), style, "test-index-peek", 100, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(1000.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("the index page is open"));
        vcx.update(|_, cx| ed.update(cx, actions::toggle_unlisted_tray));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        // The row the card is open for, and the one the page keeps lit.
        let shown = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let open = shell.read(cx).note_peek().read(cx).contents_row(ed.entity_id()).map(str::to_owned);
                if let Some(key) = &open {
                    assert!(ed.read(cx).prose_peek.is_contents_source(key));
                }
                open
            })
        };
        let waiting = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_waiting_for_contents())
        };
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let listed = |vcx: &mut VisualTestContext, href: &str| {
            vcx.update(|_, cx| {
                let ix = ed.read(cx).index_view.as_ref().unwrap();
                let id = ix
                    .slots
                    .iter()
                    .find_map(|s| match s {
                        IndexSlot::Entry(r) if r.href == href => Some(r.ix_id.clone()),
                        _ => None,
                    })
                    .expect("a row for the note");
                let at = ix.shot_bounds.borrow().rows[&id].center();
                (id, at)
            })
        };
        let ctrl = Modifiers { control: true, ..Default::default() };
        let beside = point(px(3.0), px(990.0));
        let grace = Duration::from_millis(motion::LINK_PREVIEW_LEAVE_GRACE_MS);

        // Resting without Ctrl opens nothing, nor does Ctrl as part of a shortcut.
        let ((a, on_a), (b, on_b)) = (listed(vcx, "a.md"), listed(vcx, "b.md"));
        vcx.simulate_mouse_move(on_b, None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 4);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        vcx.simulate_keystrokes("ctrl-f9");
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_modifiers_change(Modifiers::default());

        // Held long enough, the card opens. It stays without Ctrl, and while the
        // pointer is on it.
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        vcx.simulate_mouse_move(on_b, None, Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), Some(b.clone()));
        vcx.simulate_modifiers_change(Modifiers::default());
        rest(vcx, grace * 2);
        assert_eq!(shown(vcx), Some(b.clone()));
        let card = vcx
            .update(|_, cx| shell.read(cx).note_peek().read(cx).card_bounds())
            .expect("the card was painted");
        vcx.simulate_mouse_move(card.center(), None, Modifiers::default());
        rest(vcx, grace * 2);
        assert_eq!(shown(vcx), Some(b));

        // The row above, with Ctrl: the card changes over sooner.
        vcx.simulate_mouse_move(on_a, None, ctrl);
        rest(vcx, motion::PEEK_RETARGET_HOVER);
        assert_eq!(shown(vcx), Some(a));

        // Beside both, it closes.
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        rest(vcx, grace * 2);
        assert_eq!(shown(vcx), None);

        // The rows change places under a resting pointer: Ctrl opens the note
        // that is there now.
        vcx.simulate_mouse_move(on_a, None, Modifiers::default());
        for (text, name) in
            [("# Vault\n\n- [B](b.md)\n- [A](a.md)\n", "b.md"), ("# Vault\n\n- [A](a.md)\n- [B](b.md)\n", "a.md")]
        {
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.replace_text_in_memory(text.into(), cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.simulate_modifiers_change(ctrl);
            rest(vcx, motion::LINK_PREVIEW_CTRL);
            assert!(shown(vcx).is_some(), "no card for {name}");
            let path = vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).active_path().map(|p| p.to_path_buf()));
            assert_eq!(path.unwrap().file_name().unwrap(), name);
            vcx.simulate_modifiers_change(Modifiers::default());
            vcx.update(|_, cx| shell.read(cx).note_peek().clone().update(cx, |p, cx| p.close_contents(None, cx)));
            vcx.simulate_mouse_move(beside, None, Modifiers::default());
            rest(vcx, grace * 2);
            vcx.simulate_mouse_move(on_a, None, Modifiers::default());
        }
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        rest(vcx, grace * 2);
        assert_eq!(shown(vcx), None);

        // An Edit click selects the row. Ctrl still works without a mouse move.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let (b, on_b) = listed(vcx, "b.md");
        vcx.simulate_mouse_move(on_b, None, Modifiers::default());
        vcx.simulate_click(on_b, Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), Some(b));
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        rest(vcx, grace * 2);

        // Right-click consumes the press before the row. The uncovered row
        // above the menu cannot start a wait by motion or by Ctrl alone.
        let (_, on_a) = listed(vcx, "a.md");
        vcx.simulate_mouse_move(on_b, None, ctrl);
        assert!(waiting(vcx));
        vcx.simulate_mouse_down(on_b, MouseButton::Right, ctrl);
        assert!(!waiting(vcx));
        vcx.simulate_mouse_up(on_b, MouseButton::Right, ctrl);
        assert!(vcx.update(|_, cx| ed.read(cx).ctx_menu.is_some()));
        vcx.simulate_mouse_move(on_a, None, ctrl);
        assert!(!waiting(vcx));
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_ctx_menu(true, w, cx)));
        vcx.run_until_parked();

        // A menu opened elsewhere during the wait also blocks completion.
        vcx.simulate_mouse_move(on_a, None, ctrl);
        assert!(waiting(vcx));
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.try_open_index_ctx_menu(on_b, w, cx);
            assert!(e.ctx_menu.is_some());
        }));
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_ctx_menu(true, w, cx)));
        vcx.run_until_parked();

        // The editor consumes Ctrl+wheel for zoom before the row can see it.
        vcx.simulate_mouse_move(on_a, None, ctrl);
        assert!(waiting(vcx));
        let settings = crate::settings::current();
        vcx.simulate_event(gpui::ScrollEvent {
            position: on_a,
            delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: ctrl,
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        crate::settings::set(settings);
        assert!(!waiting(vcx));
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        // A row reached by a drag that moves nothing: Ctrl works once the button is up.
        let unlisted_at = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                ed.read(cx).index_view.as_ref().unwrap().shot_bounds.borrow().unlisted_rows["extra.md"].center()
            })
        };
        let extra = Some("unlisted:extra.md".to_string());
        let unlisted = unlisted_at(vcx);
        vcx.simulate_mouse_move(on_a, None, Modifiers::default());
        vcx.simulate_mouse_down(on_a, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(unlisted, MouseButton::Left, Modifiers::default());
        assert!(vcx.update(|_, cx| ed.read(cx).is_moving_index_row()));
        vcx.simulate_modifiers_change(ctrl);
        assert!(!waiting(vcx));
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_mouse_up(unlisted, MouseButton::Left, Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        assert!(waiting(vcx));
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), extra);
        vcx.simulate_modifiers_change(Modifiers::default());

        // The row goes while its card is open: a move over its old place closes the card.
        let toggle_tray = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| ed.update(cx, actions::toggle_unlisted_tray));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        toggle_tray(vcx);
        vcx.simulate_mouse_move(unlisted + point(px(1.0), px(0.0)), None, Modifiers::default());
        rest(vcx, grace * 2);
        assert_eq!(shown(vcx), None);
        vcx.simulate_mouse_move(beside, None, Modifiers::default());

        // The row goes under the resting pointer: neither Ctrl nor a wait that
        // had started opens a card at its old place.
        for ctrl_first in [false, true] {
            toggle_tray(vcx);
            let unlisted = unlisted_at(vcx);
            vcx.simulate_mouse_move(unlisted, None, if ctrl_first { ctrl } else { Modifiers::default() });
            assert_eq!(waiting(vcx), ctrl_first);
            toggle_tray(vcx);
            vcx.simulate_modifiers_change(ctrl);
            rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
            assert_eq!((waiting(vcx), shown(vcx)), (false, None));
            vcx.simulate_modifiers_change(Modifiers::default());
            vcx.simulate_mouse_move(beside, None, Modifiers::default());
        }
        toggle_tray(vcx);

        // Source takes the place of the page and its rows.
        let set_mode = |vcx: &mut VisualTestContext, mode| {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        let (a, on_a) = listed(vcx, "a.md");
        vcx.simulate_mouse_move(on_a, None, Modifiers::default());
        set_mode(vcx, crate::modes::Mode::Source);
        vcx.simulate_modifiers_change(ctrl);
        assert!(!waiting(vcx));
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_mouse_move(beside, None, Modifiers::default());
        set_mode(vcx, crate::modes::Mode::Edit);

        // A note that is not listed; a press on its row closes the card.
        let unlisted = unlisted_at(vcx);
        vcx.simulate_mouse_move(unlisted, None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), extra);
        vcx.simulate_mouse_down(unlisted, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!((waiting(vcx), shown(vcx)), (false, None));
        vcx.simulate_mouse_move(beside, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(beside, MouseButton::Left, Modifiers::default());

        // The last tab closes with the card of one of its rows open.
        vcx.simulate_mouse_move(on_a, None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert_eq!(shown(vcx), Some(a));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.remove(0, w, cx)));
        vcx.run_until_parked();
        assert_eq!(shown(vcx), None);
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert_eq!(shown(vcx), None);
    }
}
