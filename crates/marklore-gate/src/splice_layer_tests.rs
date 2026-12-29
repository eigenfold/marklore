#[cfg(test)]
mod suite {
    #[cfg(feature = "shot")]
    use std::path::{Path, PathBuf};
    #[cfg(feature = "shot")]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(feature = "shot")]
    use std::sync::{Mutex, MutexGuard};

    #[cfg(feature = "shot")]
    use gpui::{
        AppContext as _, Bounds, Entity, Modifiers, MouseButton, VisualTestContext, Window, point,
        px, size,
    };
    #[cfg(feature = "shot")]
    use marklore_core::edit::TextPath;

    #[cfg(feature = "shot")]
    use crate::editor::Editor;
    #[cfg(feature = "shot")]
    use crate::linkpreview::{
        NotePeek, PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekTrigger,
    };
    #[cfg(feature = "shot")]
    use crate::modes::Mode;
    #[cfg(feature = "shot")]
    use crate::outline::outline_render_count;
    #[cfg(feature = "shot")]
    use crate::sectionfold::editor_render_count;
    #[cfg(feature = "shot")]
    use crate::settings::{LinkPreviewMode, OutlinePlacement, Settings};
    #[cfg(feature = "shot")]
    use crate::shell::{Shell, shell_render_count};
    #[cfg(feature = "shot")]
    use crate::source::source_render_count;
    #[cfg(feature = "shot")]
    use crate::tabs::tab_strip_render_count;

    #[cfg(feature = "shot")]
    static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
    #[cfg(feature = "shot")]
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    #[cfg(feature = "shot")]
    struct SettingsGuard {
        prev: Settings,
        _lock: MutexGuard<'static, ()>,
    }

    #[cfg(feature = "shot")]
    impl SettingsGuard {
        fn apply(f: impl FnOnce(&mut Settings)) -> Self {
            let lock = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev = crate::settings::current();
            let mut next = prev.clone();
            f(&mut next);
            crate::settings::set(next);
            Self { prev, _lock: lock }
        }
    }

    #[cfg(feature = "shot")]
    impl Drop for SettingsGuard {
        fn drop(&mut self) {
            crate::settings::set(self.prev.clone());
        }
    }

    #[cfg(feature = "shot")]
    struct TempDirGuard(PathBuf);

    #[cfg(feature = "shot")]
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "marklore-splice-layer-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    #[cfg(feature = "shot")]
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(feature = "shot")]
    fn peek_note_markdown() -> String {
        let mut s = String::from(
            "# Peek Title\n\n\
             <details>\n\
             <summary>Fold details</summary>\n\n\
             Detail paragraph one with enough text to have non-trivial natural height inside the preview card.\n\n\
             Detail paragraph two with additional words so layout wraps across multiple lines.\n\n\
             Detail paragraph three completing the expandable section body.\n\n\
             </details>\n\n",
        );
        for i in 1..=40 {
            s.push_str(&format!(
                "Preview body paragraph {i:02} providing tall scrollable content inside the note peek card.\n\n"
            ));
        }
        s
    }

    #[cfg(feature = "shot")]
    fn long_editor_markdown(tag: &str) -> String {
        let mut s = format!("# Main Note {tag}\n\n");
        for i in 1..=30 {
            s.push_str(&format!(
                "## Section {i:02}\n\n\
                 Paragraph A in section {i:02} ({tag}) with enough words to overflow the editor and source viewports.\n\n\
                 Paragraph B in section {i:02} ({tag}) ensuring every list container has plenty of scrollable height.\n\n"
            ));
        }
        s
    }

    #[cfg(feature = "shot")]
    fn decision_total(d: [u64; 3]) -> u64 {
        d[0] + d[1] + d[2]
    }

    #[cfg(feature = "shot")]
    fn active_layer_decisions(d: [u64; 3]) -> u64 {
        d[1] + d[2]
    }

    #[cfg(feature = "shot")]
    fn quad_snapshot(window: &Window) -> Vec<String> {
        window
            .painted_quads()
            .into_iter()
            .map(|q| {
                format!(
                    "{:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                    q.border_style,
                    q.bounds,
                    q.content_mask,
                    q.background,
                    q.border_color,
                    q.corner_radii,
                    q.border_widths
                )
            })
            .collect()
    }

    #[cfg(feature = "shot")]
    fn compare_with_unlayered_redraw(
        w: &mut Window,
        cx: &mut gpui::App,
        snapshots: &[(&str, Vec<String>, Vec<String>)],
    ) {
        w.set_scroll_layers(false);
        w.refresh();
        w.draw(cx).clear(cx);
        let quads_ref = quad_snapshot(w);
        let sprites_ref = w.painted_sprites();
        for (label, quads, sprites) in snapshots {
            assert_eq!(
                *quads, quads_ref,
                "{label}: painted quads diverged from unlayered redraw"
            );
            assert_eq!(
                *sprites, sprites_ref,
                "{label}: painted sprites diverged from unlayered redraw"
            );
        }
        w.set_scroll_layers(true);
    }

    #[cfg(feature = "shot")]
    fn open_peek(
        shell: &Entity<Shell>,
        peek_path: &Path,
        anchor_x: f32,
        vcx: &mut VisualTestContext,
    ) -> Entity<NotePeek> {
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        let req = PeekRequest {
            path: peek_path.to_owned(),
            library_root: None,
            location: PeekLocation::Top,
            placement: PeekPlacement::InlineRect(Bounds::new(
                point(px(anchor_x), px(80.0)),
                size(px(100.0), px(24.0)),
            )),
            trigger: PeekTrigger::Explicit,
            source: PeekSourceKind::ContentsRow {
                list: peek.entity_id(),
                key: "splice-row".into(),
            },
            return_focus: None,
            step: None,
            on_open: None,
            above_modal: false,
            live_doc: None,
        };
        vcx.update(|_, cx| peek.update(cx, |pk, cx| pk.request(req, cx)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let pk = peek.read(cx);
            assert!(pk.is_visible(), "note peek card must be visible");
            assert!(pk.body_bounds().is_some(), "note peek body must be painted");
        });
        peek
    }

    #[cfg(feature = "shot")]
    fn arm_peek_details_fold(peek: &Entity<NotePeek>, vcx: &mut VisualTestContext) {
        vcx.update(|_, cx| {
            cx.set_reduce_motion(false);
            peek.update(cx, |pk, cx| pk.toggle_details(&TextPath::top(1), true, cx));
        });
        // Frame 1: `FoldAnim` moves Pending(None) -> Pending(Some(seq1)),
        // `FoldClip::prepaint` seeds `natural_h`, and `ArrivalView` records
        // `loaded.list.version` in its `OffsetReads`.
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn editor_scroll_layer_survives_shell_splice_rollback_and_lifecycle() {
        let _settings = SettingsGuard::apply(|s| {
            s.edit_split = false;
            s.outline_placement = OutlinePlacement::Hidden;
            s.link_preview = LinkPreviewMode::Hover;
        });
        let dir = TempDirGuard::new("editor");
        let main_note = dir.path().join("main.md");
        let peek_note = dir.path().join("peek.md");
        std::fs::write(&main_note, long_editor_markdown("initial")).unwrap();
        std::fs::write(&peek_note, peek_note_markdown()).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.path().join("settings.cfg");
        let open = main_note.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(true);
            Shell::new(
                Some(open),
                Default::default(),
                style,
                "test-splice-editor",
                18,
                settings_path,
                w,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| shell.read(cx).editor().expect("active editor").clone());

        // Promote Editor's `gpui::list` to a scroll layer.
        let before_promote = gpui::scroll_layer_decisions();
        for _ in 0..6 {
            vcx.update(|w, cx| {
                ed.read(cx).list.scroll_by(px(48.0));
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
        }
        let after_promote = gpui::scroll_layer_decisions();
        vcx.update(|_, cx| {
            let top = ed.read(cx).list.logical_scroll_top();
            assert!(
                top.item_ix > 0 || top.offset_in_item > px(0.0),
                "editor list did not scroll"
            );
        });
        assert!(
            active_layer_decisions(after_promote) > active_layer_decisions(before_promote),
            "expected editor list scroll layer to be active before rollback: {before_promote:?} -> {after_promote:?}"
        );

        let peek = open_peek(&shell, &peek_note, 900.0, vcx);
        vcx.update(|w, cx| {
            let focus = ed.read(cx).focus.clone();
            w.focus(&focus, cx);
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        arm_peek_details_fold(&peek, vcx);

        // Speculative rollback frame: moving focus from `ed.focus` to
        // `card_focus` marks `Editor` and `NotePeekCardView` dirty while
        // leaving `Shell` and `ArrivalView` clean (`ArrivalView` is an
        // `offset_reader` of `loaded.list.version`).
        vcx.update(|w, cx| {
            let card_focus = peek.read(cx).card_focus_handle().clone();
            w.focus(&card_focus, cx);
            let sh0 = shell_render_count();
            let ed0 = editor_render_count();
            let dec0 = gpui::scroll_layer_decisions();
            w.draw(cx).clear(cx);
            let sh_delta = shell_render_count() - sh0;
            let ed_delta = editor_render_count() - ed0;
            let dec_delta = decision_total(gpui::scroll_layer_decisions()) - decision_total(dec0);
            assert_eq!(sh_delta, 1, "expected Shell to rebuild once after splice rollback");
            assert_eq!(
                ed_delta, 2,
                "expected Editor to render in speculative splice and again on Shell retry"
            );
            assert!(
                dec_delta >= 2,
                "expected scroll layer policy to run on speculative pass and retry (delta={dec_delta})"
            );
        });
        vcx.run_until_parked();

        // Post-rollback lifecycle on the same window with scroll layers kept on.
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        for _ in 0..3 {
            vcx.update(|w, cx| {
                ed.read(cx).list.scroll_by(px(40.0));
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
        }
        // Small scroll nudge exercising scrollbar-only updates.
        vcx.update(|w, cx| {
            ed.read(cx).list.scroll_by(px(1.0));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Mouse click over the editor viewport (`input::before_dispatch`).
        let editor_center = vcx.update(|_, cx| ed.read(cx).list.viewport_bounds().center());
        vcx.simulate_mouse_down(editor_center, MouseButton::Left, Modifiers::default());
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        // Edit document (kept clean so external reload applies later).
        let edited = long_editor_markdown("edited");
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.apply_document_text(edited, false, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Switch to Read mode, fold and unfold section 0, then return to Edit.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Read, w, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.toggle_section(0, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.toggle_section(0, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Resize window.
        vcx.simulate_resize(size(px(1080.0), px(720.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        // External reload.
        let reloaded = long_editor_markdown("reloaded");
        vcx.update(|w, cx| {
            assert!(
                ed.update(cx, |e, cx| e.reload_external_text(&reloaded, cx)),
                "external reload should apply to clean editor"
            );
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Settle motion and verify painted output matches a fresh unlayered redraw.
        // The switch itself takes a frame or two: tabs and toolbar go to their
        // end places on the frames after it.
        vcx.update(|_, cx| cx.set_reduce_motion(true));
        for _ in 0..4 {
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        }
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let quads = quad_snapshot(w);
            let sprites = w.painted_sprites();
            compare_with_unlayered_redraw(
                w,
                cx,
                &[("editor after rollback lifecycle", quads, sprites)],
            );
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn split_source_item_count_change_survives_shell_splice_rollback() {
        let _settings = SettingsGuard::apply(|s| {
            s.edit_split = true;
            s.rich_edit = true;
            s.outline_placement = OutlinePlacement::Hidden;
            s.link_preview = LinkPreviewMode::Hover;
        });
        let dir = TempDirGuard::new("split-source");
        let main_note = dir.path().join("main.md");
        let peek_note = dir.path().join("peek.md");
        std::fs::write(&main_note, long_editor_markdown("split")).unwrap();
        std::fs::write(&peek_note, peek_note_markdown()).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.path().join("settings.cfg");
        let open = main_note.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(true);
            Shell::new(
                Some(open),
                Default::default(),
                style,
                "test-splice-source",
                18,
                settings_path,
                w,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        let (ed, src) = vcx.update(|w, cx| {
            let ed = shell.read(cx).editor().expect("active editor").clone();
            // The source stands beside the note only while it is edited.
            ed.update(cx, |e, cx| e.set_mode(Mode::Edit, w, cx));
            let src = ed
                .read(cx)
                .modes
                .source
                .clone()
                .expect("split mode creates SourceView");
            (ed, src)
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();

        // Keep focus on `ed.focus` (not `src.focus`) so blurring to `card_focus`
        // does not flush pending Source edits synchronously.
        vcx.update(|w, cx| {
            let focus = ed.read(cx).focus.clone();
            w.focus(&focus, cx);
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        // Promote SourceView's `gpui::list` to a scroll layer.
        let before_promote = gpui::scroll_layer_decisions();
        for _ in 0..6 {
            vcx.update(|w, cx| {
                src.read(cx).list.scroll_by(px(48.0));
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
        }
        let after_promote = gpui::scroll_layer_decisions();
        assert!(
            active_layer_decisions(after_promote) > active_layer_decisions(before_promote),
            "expected SourceView scroll layer to be active before rollback: {before_promote:?} -> {after_promote:?}"
        );

        let peek = open_peek(&shell, &peek_note, 900.0, vcx);
        vcx.update(|w, cx| {
            let focus = ed.read(cx).focus.clone();
            w.focus(&focus, cx);
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();

        arm_peek_details_fold(&peek, vcx);

        // Insert 5 lines at SourceView's visible top (changes `item_count` and
        // notifies only `SourceView`, leaving `Editor` and `Shell` unnotified).
        // Do not call `run_until_parked()` before drawing so the debounced sync
        // timer has not fired.
        vcx.update(|w, cx| {
            let at = src.read(cx).top_offset();
            assert!(src.update(cx, |v, cx| {
                v.apply_replace_from_editor(
                    at..at,
                    "SPLICE-ROW-1\nSPLICE-ROW-2\nSPLICE-ROW-3\nSPLICE-ROW-4\nSPLICE-ROW-5\n",
                    None,
                    false,
                    cx,
                )
            }));
            let card_focus = peek.read(cx).card_focus_handle().clone();
            w.focus(&card_focus, cx);

            let sh0 = shell_render_count();
            let src0 = source_render_count();
            let dec0 = gpui::scroll_layer_decisions();
            w.draw(cx).clear(cx);
            let sh_delta = shell_render_count() - sh0;
            let src_delta = source_render_count() - src0;
            let dec_delta = decision_total(gpui::scroll_layer_decisions()) - decision_total(dec0);
            assert_eq!(sh_delta, 1, "expected Shell to rebuild once after splice rollback");
            assert_eq!(
                src_delta, 2,
                "expected SourceView to render in speculative splice and again on Shell retry"
            );
            assert!(
                dec_delta >= 2,
                "expected scroll layer policy to run on speculative pass and retry (delta={dec_delta})"
            );
            let quads_rb = quad_snapshot(w);
            let sprites_rb = w.painted_sprites();

            // Immediate reuse draw with the same frozen FrameTick and layers on.
            w.draw(cx).clear(cx);
            let quads_reuse = quad_snapshot(w);
            let sprites_reuse = w.painted_sprites();

            compare_with_unlayered_redraw(
                w,
                cx,
                &[
                    ("split source rollback frame", quads_rb, sprites_rb),
                    ("split source reuse frame", quads_reuse, sprites_reuse),
                ],
            );
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn outline_uniform_list_and_tab_strip_div_survive_shell_splice_rollback() {
        // Part A: OutlineView.cached (`uniform_list`).
        {
            let _settings = SettingsGuard::apply(|s| {
                s.edit_split = false;
                s.outline_placement = OutlinePlacement::Right;
                s.link_preview = LinkPreviewMode::Hover;
            });
            let dir = TempDirGuard::new("outline");
            let main_note = dir.path().join("main.md");
            let peek_note = dir.path().join("peek.md");
            std::fs::write(&main_note, long_editor_markdown("outline")).unwrap();
            std::fs::write(&peek_note, peek_note_markdown()).unwrap();

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let style = crate::initial_text_style(&crate::settings::current());
            let settings_path = dir.path().join("settings.cfg");
            let open = main_note.clone();
            let (shell, vcx) = cx.add_window_view(move |w, cx| {
                w.set_scroll_layers(true);
                let mut s = Shell::new(
                    Some(open),
                    Default::default(),
                    style,
                    "test-splice-outline",
                    18,
                    settings_path,
                    w,
                    cx,
                );
                s.outline_visible = true;
                s
            });
            vcx.simulate_resize(size(px(1280.0), px(360.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();

            // Promote OutlineView's `uniform_list` to a scroll layer.
            let before_promote = gpui::scroll_layer_decisions();
            // The offset is set directly: a wheel event draws a frame of its
            // own, and a still frame after it breaks the row of scrolled
            // frames a layer needs.
            for i in 1..=6 {
                vcx.update(|w, cx| {
                    shell.read(cx).outline_view.read(cx).scroll_to_offset_y(48.0 * i as f32);
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
            }
            let after_promote = gpui::scroll_layer_decisions();
            let offset_y = vcx.update(|_, cx| {
                shell.read(cx).panel_scroll_offset("outline", cx).unwrap()
            });
            assert!(offset_y > 0.0, "outline uniform_list did not scroll (offset={offset_y})");
            assert!(
                active_layer_decisions(after_promote) > active_layer_decisions(before_promote),
                "expected outline uniform_list scroll layer to be active before rollback: {before_promote:?} -> {after_promote:?}"
            );

            let ov = vcx.update(|_, cx| shell.read(cx).outline_view.clone());
            let peek = open_peek(&shell, &peek_note, 300.0, vcx);
            vcx.update(|w, cx| {
                let fh = ov.update(cx, |v, cx| v.focus_list_for_script(cx));
                w.focus(&fh, cx);
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();

            arm_peek_details_fold(&peek, vcx);

            vcx.update(|w, cx| {
                let card_focus = peek.read(cx).card_focus_handle().clone();
                w.focus(&card_focus, cx);
                let sh0 = shell_render_count();
                let ov0 = outline_render_count();
                let dec0 = gpui::scroll_layer_decisions();
                w.draw(cx).clear(cx);
                let sh_delta = shell_render_count() - sh0;
                let ov_delta = outline_render_count() - ov0;
                let dec_delta = decision_total(gpui::scroll_layer_decisions()) - decision_total(dec0);
                assert_eq!(sh_delta, 1, "expected Shell to rebuild once after outline splice rollback");
                assert_eq!(
                    ov_delta, 2,
                    "expected OutlineView to render in speculative splice and again on Shell retry"
                );
                assert!(
                    dec_delta >= 2,
                    "expected scroll layer policy to run on speculative pass and retry (delta={dec_delta})"
                );
                let quads_rb = quad_snapshot(w);
                let sprites_rb = w.painted_sprites();

                w.draw(cx).clear(cx);
                let quads_reuse = quad_snapshot(w);
                let sprites_reuse = w.painted_sprites();

                compare_with_unlayered_redraw(
                    w,
                    cx,
                    &[
                        ("outline rollback frame", quads_rb, sprites_rb),
                        ("outline reuse frame", quads_reuse, sprites_reuse),
                    ],
                );
            });
        }

        // Part B: TabStripView.cached (`div.overflow_x_scroll`).
        {
            let _settings = SettingsGuard::apply(|s| {
                s.edit_split = false;
                s.outline_placement = OutlinePlacement::Hidden;
                s.link_preview = LinkPreviewMode::Hover;
            });
            let dir = TempDirGuard::new("tab-strip");
            let main_note = dir.path().join("main.md");
            let peek_note = dir.path().join("peek.md");
            std::fs::write(&main_note, long_editor_markdown("tabs")).unwrap();
            std::fs::write(&peek_note, peek_note_markdown()).unwrap();

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| cx.set_reduce_motion(true));
            let style = crate::initial_text_style(&crate::settings::current());
            let settings_path = dir.path().join("settings.cfg");
            let open = main_note.clone();
            let extra_style = style.clone();
            let extra_settings = settings_path.clone();
            let (shell, vcx) = cx.add_window_view(move |w, cx| {
                w.set_scroll_layers(true);
                Shell::new(
                    Some(open),
                    Default::default(),
                    style,
                    "test-splice-tabs",
                    18,
                    settings_path,
                    w,
                    cx,
                )
            });
            vcx.simulate_resize(size(px(800.0), px(600.0)));
            vcx.update(|_, cx| {
                shell.update(cx, |s, cx| {
                    for i in 1..=40 {
                        let tab_path = dir.path().join(format!("extra-long-tab-name-{i:02}.md"));
                        let ed = cx.new(|cx| {
                            Editor::from_text(
                                tab_path.clone(),
                                format!("# Tab {i:02}\n"),
                                None,
                                extra_style.clone(),
                                "test-splice-tabs",
                                18,
                                extra_settings.clone(),
                                cx,
                            )
                        });
                        s.insert_tab(tab_path, ed, false, cx);
                    }
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();

            vcx.update(|_, cx| {
                let max_x = shell.read(cx).tab_scroll.max_offset().x;
                assert!(max_x > px(0.0), "tab strip must overflow horizontally (max_x={max_x:?})");
            });

            // Promote TabStripView's horizontal scrolling `div` to a scroll layer.
            let before_promote = gpui::scroll_layer_decisions();
            for i in 1..=6 {
                vcx.update(|w, cx| {
                    shell
                        .read(cx)
                        .tab_scroll
                        .set_offset(point(px(-24.0 * i as f32), px(0.0)));
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
            }
            let after_promote = gpui::scroll_layer_decisions();
            assert!(
                active_layer_decisions(after_promote) > active_layer_decisions(before_promote),
                "expected tab strip div scroll layer to be active before rollback: {before_promote:?} -> {after_promote:?}"
            );

            let ed = vcx.update(|_, cx| shell.read(cx).editor().expect("active editor").clone());
            let peek = open_peek(&shell, &peek_note, 300.0, vcx);
            vcx.update(|w, cx| {
                let focus = ed.read(cx).focus.clone();
                w.focus(&focus, cx);
                w.draw(cx).clear(cx);
            });
            vcx.run_until_parked();

            arm_peek_details_fold(&peek, vcx);

            vcx.update(|w, cx| {
                let strip_view = shell.read(cx).tab_ext.strip_view.clone();
                strip_view.update(cx, |_, cx| cx.notify());
                let card_focus = peek.read(cx).card_focus_handle().clone();
                w.focus(&card_focus, cx);

                let sh0 = shell_render_count();
                let ts0 = tab_strip_render_count();
                let dec0 = gpui::scroll_layer_decisions();
                w.draw(cx).clear(cx);
                let sh_delta = shell_render_count() - sh0;
                let ts_delta = tab_strip_render_count() - ts0;
                let dec_delta = decision_total(gpui::scroll_layer_decisions()) - decision_total(dec0);
                assert_eq!(sh_delta, 1, "expected Shell to rebuild once after tab strip splice rollback");
                assert_eq!(
                    ts_delta, 2,
                    "expected TabStripView to render in speculative splice and again on Shell retry"
                );
                assert!(
                    dec_delta >= 2,
                    "expected scroll layer policy to run on speculative pass and retry (delta={dec_delta})"
                );
                let quads_rb = quad_snapshot(w);
                let sprites_rb = w.painted_sprites();

                // Reuse draw plus one more horizontal scroll step.
                shell
                    .read(cx)
                    .tab_scroll
                    .set_offset(point(px(-24.0 * 7.0), px(0.0)));
                w.draw(cx).clear(cx);
                let quads_reuse = quad_snapshot(w);
                let sprites_reuse = w.painted_sprites();

                compare_with_unlayered_redraw(
                    w,
                    cx,
                    &[
                        ("tab strip reuse frame", quads_reuse, sprites_reuse),
                    ],
                );
                // Sanity: rollback frame itself painted non-empty quads/sprites.
                assert!(!quads_rb.is_empty());
                assert!(!sprites_rb.is_empty());
            });
        }
    }
}
