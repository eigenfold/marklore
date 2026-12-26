# GPUI rules for the gate

How code in this repository talks to GPUI (the vendored `gpui-fast`, imported as `gpui`). Visual numbers live in `DESIGN.md`; this file is about code. When a signature is not in this file and you are not sure of it, `git grep` it in `vendor/gpui-fast/src/` (and `vendor/gpui-fast-windows/src/` for Windows text and windows) before writing it. Never write a GPUI call from memory of another GPUI version.

## Imports and types

1. `gpui` is `gpui_fast` renamed (`crates/marklore-gate/src/main.rs`, `extern crate gpui_fast as gpui`). Write `use gpui::…`, never `gpui_fast::…`.
2. State lives in `Entity<T>`; callbacks get `&mut T`, `&mut Window`, `&mut Context<T>`. The old `Model`, `View`, `ViewContext`, `WindowContext` do not exist here. Keep `WeakEntity<T>` in closures that outlive the view (`images.rs` grant dialog: `cx.weak_entity()`).
3. Colours come from `crate::theme::palette()`; sizes from `crate::shell_style::{space, radius, typography, layout, elevation}`. No literal colours or pixel numbers in chrome code; `scripts/design-lint.sh` counts them and must not rise.

## Events and state

4. UI callbacks: `cx.listener(move |this, ev, window, cx| …)` (e.g. `settings_ui/widgets.rs` `action_button`). After changing state that affects drawing, call `cx.notify()`.
5. A click inside a floating surface must not reach what is under it: `.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())` before `.on_click(…)`, as `action_button` does.
6. A `Subscription` (`cx.observe`, `cx.subscribe`, `cx.on_blur`, `cx.observe_window_activation`, `cx.observe_release`) is cancelled when dropped: store it in a field or `.detach()` it on purpose (`shell.rs` `Shell::new`).
7. Keyboard: actions with `actions!`/`bind_keys` in a key context (`dialog.rs`: `DialogAccept`/`DialogCancel` in context `"Dialog"`). Modal surfaces track their own focus handle and stop key propagation so the editor underneath does not type (`dialog.rs` `DialogFocus`).

## Work off the main thread

8. Blocking work (disk, decoding, rasterising, parsing a big note) goes to `cx.background_executor().spawn(async move { … })`; await it inside `cx.spawn(async move |this, cx| …)` and apply the result with `this.update(cx, |this, cx| { …; cx.notify(); })` (`extsync.rs`, `images.rs` `start_variant`/`finish_variant`).
9. Dropping a `Task` cancels it. Replaceable work (debounce, latest request wins) keeps an `Option<Task<()>>` field; only fire-and-forget work calls `.detach()` (`backlinks.rs`).
10. A result that arrives late must check it still applies (same root, same epoch, same setting) before it writes state (`tree.rs` `fetch`: `listing_epoch`).
11. Images handed to GPUI (`RenderImage`) are freed with `cx.drop_image` when their owner goes away (`images.rs`: `cx.observe_release(&entity, |store, cx| store.drop_all(cx))`).

## Floating surfaces

12. Menus, popovers, dialogs and tooltips are drawn with `deferred(…).with_priority(…)` so they paint above the note, and `.occlude()` so the note under them gets no hover or clicks (`dialog.rs` `render`: `deferred(scrim().child(card))`).
13. Depth (border, shadow) only through `shell_style::elevation::apply_depth(el, level, theme)`; on dark modals it also adds the shadow that keeps cached note tiles from painting over the modal.
14. Dismiss on outside click with `.on_mouse_down_out(…)` that ignores the trigger's own bounds (`toolbar.rs`), plus `on_blur`/window deactivation where the surface owns focus.
15. Anchors for a popup (where a control ended up after layout) come from a zero-paint `canvas` child in prepaint, stored on the view, not guessed from constants (`settings_ui/widgets.rs` select anchors).

## Text input

16. Text fields implement `EntityInputHandler` with UTF-16 ranges so Windows IME works (`settings_ui/template_input.rs` `TemplateInput`). Reuse an existing input before writing a new one.

## Reference samples: copy these, don't write a second one

| Need | Use | File |
|---|---|---|
| Button in Settings | `action_button(id, label, width, disabled, on_press, cx)` | `settings_ui/widgets.rs` |
| Switch / select / stepper | `switch_widget`, `select_widget`, `px_stepper_widget` | `settings_ui/widgets.rs` |
| Settings row label + info icon | `render_label_with_info`, `render_row` | `settings_ui/widgets.rs` |
| Confirmation dialog | `ModalDialog` + `Editor::open_dialog`, `scrim()` | `dialog.rs`, `editor.rs` |
| Icon / icon button | `icons::icon`, `icons::standard_icon_box` | `icons.rs` |
| Toast | `shell_style::toast_frame` | `shell_style.rs` |
| Context menu | the menu builder in `ctxmenu.rs` | `ctxmenu.rs` |
| Tooltip | `crate::tooltip::Tooltip::text` | `tooltip.rs` |
| Script command for tests | a new arm in the group's `try_step` | `script/` or the feature module |

If none fits, say so in your report and explain the new helper; do not add a near-copy of an existing one (a second button helper with another size was merged once and had to be removed).

## Reuse before you add

- Markdown you produce goes through the model and the writer the editor already uses (`write.rs`, table cells through the cell writer); never format links, images, tables or escapes by hand.
- File pickers and overwrite questions are the native dialogs; never put an app prompt on top of a system one.
- Use the existing queue, worker or helper. Add no new mechanism (queue, replay, retry, cache, state flag, fallback path) unless the task asks for it or a reproduced failure needs it; for a narrow timing case, refusing or dropping the action is the default (stale preview presses are dropped, not replayed).
- Report the net line change and name any new state or mechanism you kept, with its reason in one line.

## Builds while iterating (Linux build host)

17. Sync only the files you changed: `scp -p <file> <build-host>:<clone>/<same path>`; never `scp -r` whole trees (it leaves deleted files behind and refreshes every timestamp).
18. After a compile error, iterate with `cargo xwin check --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate --message-format=short` (same profile, target and features as the real build, so it reuses its cache and checks `script/`), fixing the first one or two root errors per round. Run the full `cargo test -q -p marklore-core -p marklore-gate` and the `--features shot` build before each commit.
