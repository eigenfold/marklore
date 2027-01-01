# Vendored crates and their patches

The three gpui-fast crates below are upstream's main at 79323c8, eight commits
after v0.1.24, with these patches. The crates.io 0.1.24 of the other
gpui-fast crates goes with them.

## gpui-fast-d3d11 0.1.24 (Apache-2.0, longbridge/gpui-fast)

- `build.rs` `stage_prebuilt`, `prebuild-shaders.ps1`, `src/fast/dxbc/`,
  `src/directx_renderer.rs` (`#[cfg(gpui_runtime_shaders)]`): 16 run-time
  compiles took about 0.9 s of every launch. A build on Linux now embeds the
  bytecode in `src/fast/dxbc` (`*_vs.cso` / `*_ps.cso`, as fxc.exe does on
  Windows) when `src/fast/dxbc/source.hlsl` equals the generated source;
  otherwise `build.rs` emits `cargo:rustc-cfg=gpui_runtime_shaders`, warns, and
  `directx_renderer.rs` compiles the embedded `rounded_clip_shaders.hlsl` at
  run time with `D3DCOMPILE_OPTIMIZATION_LEVEL3`. After a shader change, run
  `prebuild-shaders.ps1 <OUT_DIR>\rounded_clip_shaders.hlsl` on Windows (same
  flags as the run-time compile, system `d3dcompiler_47.dll`) and commit the
  files it writes.
- `src/directx_renderer.rs`, `src/present_stats.rs`,
  `src/gpui_renderer_d3d11.rs`
  (marklore, re-exported by `gpui-fast-windows`): presents use sync interval 1
  (`MARKLORE_PRESENT_SYNC=0` restores upstream's 0, which lets a frame landing
  in the same refresh as the one before replace it, so the next refresh repeats
  a frame); primary swap chains opt into
  `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT` with maximum frame
  latency 1 (and `IDXGIDevice1::SetMaximumFrameLatency(1)`) so the frame queue
  stays bounded without jittering glides; after each present the swap chain's
  frame statistics are kept for the app to read (`present_stats::take`), so the
  gate's glide log says how many refreshes each frame stayed on screen.
  `present_stats` also records QPC input/frame/present timestamps,
  `SyncQPCTime`, DWM timing (`dwm_timing`), `refresh_period`, optional live
  swap-chain stats polling (`poll_live_stats`) for input-to-photon measurement,
  and the active frame's draw reason (`DrawReason`, `note_scheduled_draw`,
  `note_frame_begin`/`note_frame_end`, `active_draw_reason`) plus
  `last_present_count` for `MARKLORE_FRAME_LOG=1`,
  and `last_present_qpc` for the frame pacing below.
- `src/window_theme.rs`, `src/directx_renderer.rs`, `src/fast/partial.rs`,
  `src/gpui_renderer_d3d11.rs` (marklore, re-exported by `gpui-fast-windows`):
  `window_theme::set` stores the theme clear colour and appearance override so
  opaque DirectX clear colour, initial `hbrBackground` brush, and DWM dark
  titlebar attribute match the app theme before opening and when switching
  themes at run time, preventing a white/light flash in dark mode.
- `src/directx_renderer.rs` `present_to_image` (marklore, `test-support` only):
  runs the real `DirectXRenderer::draw` path (latency waitable, `partial::draw`
  or full `render`, backbuffer readback before flip, and `swap_chain.Present`)
  for hidden scripted checks without showing or activating the window.
- `src/directx_atlas.rs`, `src/directx_renderer.rs`,
  `src/fast/dynamic_textures.rs`, `src/fast/layers/tile_cache.rs` (marklore,
  `test-support` only): read-only `mem_stats()` / `gpu_mem_stats()` getters
  reporting DirectX atlas texture counts/bytes, dynamic texture bytes, and
  scroll-layer tile cache bytes.
- `src/fast/frame.rs`, `src/headless.rs`, `src/fast/layers/tests.rs` (marklore,
  tests only): the text gamma and contrast are one value per thread under test,
  so a test that creates a renderer does not change what another one draws.

## gpui-fast-windows 0.1.24 (Apache-2.0, longbridge/gpui-fast)

- `src/gpui_platform_windows.rs` (marklore): re-exports
  `gpui_renderer_d3d11::{present_stats, window_theme}` (under `feature = "d3d11"`) and `SaveOverwriteInfo` /
  `take_save_dialog_overwrite` / `set_save_overwrite_prompt` so downstream callers keep stable imports.
- `src/window.rs` `render_to_image` and `present_to_image` (marklore,
  `test-support` only, used by the gate's scripted runs): a window that is
  never shown gets no `WM_SIZE`, so its render target stays 1×1 and the
  read-back frame is one pixel; the patch sizes the renderer to the window's
  logical size times its scale first and forwards `present_to_image` to the
  D3D11 renderer.
- `src/direct_write.rs` `recommended_rendering_mode_for_scale` + `gpui-fast`
  `PlatformTextSystem::recommended_rendering_mode_for_scale` (marklore): selects
  grayscale antialiasing at display scale >= 2.0 and ClearType subpixel below
  2.0 when `TextRenderingMode::PlatformDefault` is active.
- `src/direct_write.rs` `rendering_mode` (marklore): glyphs are rasterised in
  `NATURAL_SYMMETRIC` mode with grid fitting off, instead of the font's
  recommended mode (hinted GDI modes for Microsoft YaHei UI looked thin and
  grainy). `MARKLORE_DW_MODE` (recommended / natural / gdi_natural /
  gdi_classic) and `MARKLORE_DW_GRID` (on / recommended) bring the old choices
  back for comparisons.
- `src/direct_write.rs` `system_font_rendering_params` (marklore, moved from
  `directx_renderer.rs` `get_font_info` in 0.1.22): enhanced contrast is fixed
  at 2.2 for grayscale and ClearType text instead of the system's value.
  `MARKLORE_DW_CONTRAST` (a number, or `system`) and `MARKLORE_DW_GAMMA`
  override it for comparisons.
- `src/direct_write.rs` `force_emoji_presentation` (marklore): a cluster that
  asks for emoji presentation (a character followed by U+FE0F or U+20E3, with
  its modifiers and U+200D joins) is given to `Segoe UI Emoji`. DirectWrite
  kept it in the first font that had all its characters, so keycaps drew a
  monochrome frame apart from the digit, and U+00A9 + U+FE0F stayed a text glyph.
- `src/direct_write.rs` `order_keycap_marks` (marklore): a keycap written as
  digit, U+20E3, U+FE0F is shaped in the standard order (U+FE0F first). The emoji
  font does not join the other order, and the frame covered the next character.
- `src/direct_write.rs` `layout_line` (marklore): cache `IDWriteTextFormat1`
  by `(FontId, font_size, tab_interval)` and reading direction, and run cached
  shaping under a shared read lock (`self.state.read()`) so off-thread
  pre-shaping runs concurrently with UI-thread text shaping and glyph
  rasterization.
- `src/direct_write.rs` `add_font_files` + `gpui-fast`
  `PlatformTextSystem::add_font_files` / `TextSystem::add_font_files` (marklore):
  registers prepared `.ttf` fonts from disk via `CreateFontFileReference` and
  clears `font_to_font_id` + `text_formats` on registration so reading/UI fonts
  are memory-mapped lazily instead of held in DirectWrite private memory.
- `src/direct_write.rs` `get_font_names_from_collection`, `all_font_names`
  (marklore): the list of families has each family's English name beside the one
  in the system's language. Upstream lists only the latter, so on a Chinese
  Windows `Microsoft YaHei` was "微软雅黑" alone and a font looked up by its
  English name counted as not installed.
- `src/direct_write.rs`, `src/window.rs`, `src/graphics.rs` (marklore,
  `test-support` only): exposes DirectWrite `mem_stats()` and forwards window
  `gpu_mem_stats()` / `present_to_image()`.
- `src/window.rs` `resize` (marklore): `SetWindowPos` adds `SWP_NOACTIVATE |
  SWP_NOZORDER` to `SWP_NOMOVE`, so resizing never activates or raises the
  window. Upstream's call activated it: a hidden `--script` window that ran
  `resize` became the foreground window and took the user's keystrokes.
- `src/events.rs` `handle_move_msg` (marklore): every move asks Windows which
  monitor the window is on. Upstream asks only when the window's centre leaves
  the logical area of the known monitor; with two monitors of different scales
  these areas can overlap, and the window kept the wrong one.
- `src/fast/frame_schedule.rs`, `src/platform.rs`, `src/events.rs` (marklore):
  when a frame request wakes the `VSyncProvider` worker from idle (no paint
  in flight and a DWM VBlank has already elapsed since the last present), it
  invalidates the window immediately instead of sleeping until the next
  `DwmFlush()`, cutting up to one refresh of input-to-present wait while
  continuing to pace active glides and animations 1:1 with `DwmFlush()`, and
  reports whether each frame was VSync-paced, immediate, or an unscheduled
  refresh to `present_stats`. A frame that asks for another without presenting
  (a finger resting on a touchpad) and a request dropped for a hidden window
  count like a present, so neither can wake the worker faster than the display.
  Upstream (0.1.23) also draws from idle at once, but calls idle only what lies
  16.7 ms after the last frame: a frame of an earlier refresh then held back the
  next input by up to a refresh. The rule above stays in `Pace::waits_for_vsync`.
- `src/window.rs` (marklore, tests only): the sample path of the file drop test is
  not one below `Users`, which our commit guard refuses.
- `src/fast/page_wheel.rs`, `src/events.rs` (marklore): `WM_MOUSEWHEEL`
  deltas that are not a multiple of `WHEEL_DELTA` (precision touchpads) are
  reported as
  `ScrollDelta::Pixels` (100/3 px a line, as Chromium), whole notches still
  as `Lines`, so the gate smooths touchpad input as Electron does.
- `src/window.rs`, `src/events.rs` (marklore): wires `window_theme` initial
  `hbrBackground` brush, DWM dark titlebar attribute, and theme-change
  refresh on `WM_PAINT`/`WM_ERASEBKGND`.
- `src/system_settings.rs`, `src/events.rs`, `src/window.rs` (marklore):
  tracks `SPI_GETCLIENTAREAANIMATION` (`should_reduce_motion` and
  `on_reduce_motion_changed`) on Windows.
- `src/platform.rs` (`file_save_dialog`, marklore): sets `FOS_OVERWRITEPROMPT`,
  a Markdown/HTML filter (including `.mkd` and `.mdown`), `SetDefaultExtension`
  (`"md"`/`"html"`) from the suggested file name, returns `S_OK` from
  `OnFolderChanging`, and implements `OnOverwrite`/`OnFileOk`
  (`take_save_dialog_overwrite`) with an explicit confirmation prompt, whose
  words the app gives (`set_save_overwrite_prompt`), so
  approved target identities are scoped to the accepted submission and cleared
  when declined or changed.
- `src/events.rs` `handle_ime_composition_inner` (marklore): an empty
  `WM_IME_COMPOSITION` (no flags, or an empty composition string) is dropped
  when the focused input has no marked text. Cancelling a composition whose
  text the app already took (`ImmNotifyIME`) sends one, and it deleted the
  selection of the input focused by then. With text marked, an empty message
  or an empty result string ends the composition as a cancel
  (`replace_and_mark_text_in_range` with no text) instead of committing an
  empty string, so the input can restore the selection it replaced.

## gpui-fast 0.1.24 (Apache-2.0, longbridge/gpui-fast)

- `src/fast/layout.rs`, `src/fast/taffy.rs` (marklore): detach a retained
  child measured as an independent root before a bounds lookup can cache
  its old ancestors' positions. In-place relayout keeps the parent link.
  Regression test in `src/fast/tests/layout.rs`.

- `src/elements/list.rs` (`quiet.md` 0007 `list-scroll-estimates`): adds
  `ListState::estimated_scroll_metrics`, `ListState::scroll_to_estimated_offset`,
  and `StateInner::average_item_height` so a scrollbar can size and drag its
  thumb across lazily measured variable-height items by estimating unrendered
  items from the mean measured height. marklore: the offset has the way up
  that `PendingScroll::Above` leaves to the next layout taken off already, and
  past-the-end positions (`item_ix >= count`) count as `(content - view).max(0)`
  in `estimated_offset_at`, `scroll_by`, and `scroll_delta_from` (avoiding a
  spurious `-1` delta when a bottom anchor resolves);
  `StateInner::held` is the place a scrollbar was pressed at, a second
  `ScrollAnchor` beside `scroll_anchor`: `ListState::hold_place` takes the
  current one, `ListState::hold_place_at` that of an estimated offset,
  `ListState::held_offset` and `ListState::scroll_to_held_place` read it, and
  `ListState::release_place`, a splice or a reset ends it. Both anchors go
  through the same `StateInner::remeasured` (`remeasure`, `remeasure_items`)
  and `StateInner::reflowed` (`src/fast/list_measure.rs`'s
  `defers_width_change`), which keep a pending place while its item is not
  measured or has no height, so that a second `remeasure` before a layout no
  longer turns it into pixels of an estimate. `ListState::hold_end`
  (`FollowState::HeldEnd`) keeps a list that does not follow its tail at its
  end by the layout's own tail following, until it is scrolled away or the
  place is released; `is_following_tail` does not report it.
  `scroll_to_estimated_offset` and `hold_place_at` keep the proportion of an
  item whose height is not measured (`PendingScroll::Proportional`), so that
  they never land past that item.
- `src/elements/list.rs` (`quiet.md` 0081 `list-set-overdraw`): adds
  `ListState::set_overdraw` so the editor can drop off-screen overdraw to zero
  while dragging the scrollbar thumb and restore it when settled.
- `src/elements/list.rs` (marklore): `ListState::scroll_by_as_wheel` scrolls as
  the list's wheel listener does (notes the scroll for the scroll layer,
  notifies the view), so a smooth-scroll frame is taken for one that only
  scrolled and the layer's rows are composited instead of painted again.
- `src/elements/list.rs` (marklore): `ListState::scroll_by` upwards past items
  of unknown height counted them as 0 px high and so went back over all of
  them at once; it now leaves `PendingScroll::Above` to the next layout, which
  measures upwards from the last known item until the distance is covered. At
  the first item, or at one whose height is not final
  (`set_item_measurement_readiness`), that layout fills the view from the place
  reached; in the second case the distance waits for the next layout. Downwards
  it counts items of unknown height at the average, instead of as 0 px. Upwards
  into an item with a hint only, it keeps the proportion of that item.
- `src/elements/list.rs`, `src/fast/list_measure.rs` (marklore):
  `ListState::measure_in_idle_frames` measures the items not yet shown in
  later frames, the deferred measurement's budget (4 ms) a frame, unless
  `pause_idle_measure(true)` (the gate pauses it while a glide runs), so the
  list's height and the scrollbar are exact soon after opening, as Electron
  lays out the whole note; `idle_unmeasured` counts what is left; `item_span`
  gives an item's window y and height outside the viewport too (the gate glides
  a caret block just past the edge into view). The summary counts items of
  unknown height (`unknown_count`): `estimated_scroll_metrics` and the average
  height count an item waiting to be measured again once, at its last height,
  where quiet.md 0007 counted it a second time at the average.
  `List::pause_idle_on_width_change` lets the editor's follow-up frame lay out
  visible rows without starting another idle pass if the pane changes width
  again. The previous idle pause is restored before prepaint returns.
- `src/elements/list.rs`, `src/fast/list_measure.rs` (marklore): adds
  `ListState::with_item_height_hints`, `ListState::set_item_height_hints`,
  `ListState::set_live_resize`, `ListState::retained_item_range`, and
  `ListState::scroll_delta_from` (plus an `O(log N)` seek in
  `scroll_to_estimated_offset` by the sum `estimated_offset_at` reads, so that
  the two agree however many items there are);
  idle measurement walks `fast_unrendered.0` up to `IDLE_HINT_REFINE_LIMIT`
  (256) items so small hinted lists still refine to exact layout heights while
  larger lists only idle-measure items with unknown height (`unknown_count`).
- `src/elements/list.rs`, `src/fast/list_measure.rs` (marklore): adds
  `ListState::remeasure_item_as`, which has one item measured again and takes
  it to be as tall as the caller says until then, without a walk over the
  others, `ListState::remeasure_with_height_hints`, which replaces all height
  hints without splicing structure. It preserves scroll anchors, `held` and
  `pending_reveal` and records the item layout width `for_width` the hints
  match. Before layout, `ListState::sync_item_height_hints` replaces hints on
  request or at a different item width, filling only gaps after a splice at
  the same width. Initial hints without a width bind on first layout. Normally
  a width change discards hints for any other width, including in idle lists.
  Two paths retain old heights temporarily:
  - During live resize after first layout, width invalidation waits until the
    first prepaint after release, even if the width changed back. That pass
    checks the final width and invalidates measurements.
  - A list already measuring all items (`Measure(true)`) keeps old sizes as
    provisional estimates, scaled after visible items are measured. Deferred
    passes replace them with measurements at the new width. Another resize
    restarts the pass, and a full remeasurement supersedes it.

  `StateInner::remeasured` preserves unfinished
  scroll requests (`Above`, `Reveal`, `pending_end` and provisional anchors).
  The list also provides `ListState::is_item_measured` (`test-support` only), and
  `ListState::scroll_to_reveal_measured_item`, which
  leaves a reveal to the next prepaint (`reveal_measured`), so that the item is
  placed from measured heights. `resolve_pending_reveal` no longer moves the
  list when the item is fully visible already, and places an item taller than
  the viewport at its top.
- `src/fast/layers/policy.rs`, `src/gpui.rs` (marklore, profiling only):
  thread-local counters of scroll-layer decisions and of why a container was
  drawn without its layer, exported as `scroll_layer_decisions` and
  `scroll_layer_bypass_reasons`; the gate prints them with `MARKLORE_TRACE=1`.
- `src/fast/layers/trace.rs`, with calls in `src/fast/layers/lists.rs`,
  `src/fast/layout_key.rs`, `src/elements/list.rs`, `src/window.rs` and
  `src/gpui.rs` (marklore, profiling only): what each frame of a `list` and each
  row it rendered cost, exported as `scroll_trace`; the gate writes it to a file
  with `MARKLORE_SCROLL_TRACE=1`.
- `src/platform.rs`, `src/window.rs` (`present_to_image`, `is_dirty`,
  `deferred_draw_count`, marklore, `test-support` only): exposes real-present
  readback and demand/deferred-draw observation to scripted checks without
  changing release builds.
- `src/window.rs`, `src/elements/img.rs` (`set_script_active`,
  `is_script_active`, `is_effectively_active`, `draw`,
  `schedule_image_animation_timer`, `img::request_layout`, marklore,
  `test-support` only): lets the `--script` runner opt a hidden inactive window
  into active-window `on_focus`/`on_blur` dispatch and animated-image frame
  advancement without activating the OS window; normal builds and non-script
  windows keep `script_active = false`.
- `src/text_system/line_layout.rs` (`compute_wrap_boundaries`, marklore): skips
  overflow breaks on ASCII spaces (`' '`), so a broken word followed by a space
  keeps the space hanging at the end of its line instead of starting the next
  line with a space.
- `src/text_system/line_layout.rs` (`closest_index_for_x`, marklore): compares
  against the final cluster's midpoint using `self.width` regardless of byte
  length instead of only when `self.len == 1`, so multi-byte final characters
  (CJK, emoji) hit their start on the left half and end on the right half.
- `src/elements/div.rs`, `src/window.rs`, `src/fast/retained.rs`,
  `src/fast/splice.rs`, `src/fast/layers/reuse.rs`, `src/fast/layers/paint.rs`,
  `src/fast/layers/lists.rs` (marklore): record `Div::prepaint_listener`
  (`on_children_prepainted`) callbacks and their unshifted `children_bounds`
  into `Frame::prepaint_listeners` while painting inside a scroll layer and
  replay them with shifted bounds during `carry_prepaint_records` instead of
  calling `note_uncarried`, eliminating `content_anchored` scroll-layer
  demotions on lists containing tables or resized images.
- `src/elements/list.rs`, `src/fast/layers/lists.rs`,
  `src/fast/layers/policy.rs` (marklore): track `StateInner::content_gen`
  across `reset`/`splice`/`remeasure` so unpromoted lists do not promote a
  scroll layer on a frame whose list content just changed (e.g. Enter/paste
  caret-reveal scroll); `App::set_list_overscan` (`ListOverscan`) sets how many
  viewports of rows are kept ready past the viewport (upstream's 2 by default)
  and an optional time budget a frame for them (the gate sets 1 viewport and
  1.5 ms in `main.rs`); with a budget, offscreen prepaint goes nearest-first
  (shared with `List::prepaint` across visible+overscan, walking the scroll
  direction first and persisting overscan measurements into `StateInner::items`),
  skip dead tile-hashing/overlay splitting on replayed list layers
  (`insert_layer` replays `Row::whole_part` directly without tile textures),
  cap hidden overscan painting in `end_paint_list` to
  the same budget, and prioritize unmeasured items within
  `IDLE_LOOKAHEAD_VIEWPORTS = 2.0` around the viewport nearest-first in `1.5 ms`
  idle frames (`has_idle_lookahead`). `snap_item_origin` settles its sums to
  1/128 of a device pixel before it rounds them: the list also knows the heights
  of rows kept past the viewport, and a sum over more rows differed in its last
  bits, enough to move a row by a pixel at a scale of 1.25.
- `src/elements/list.rs` (marklore): track `LayoutItemsResponse::visible_range`
  across scroll-layer-kept rows so `ListState::laid_out_item_range()` covers all
  visible viewport rows rather than collapsing to `0..0` or `k..k+1` during
  scroll replay, add `ListState::item_span_snapped()` to match list scroll-layer
  device-pixel snapping, and add `scroll_delta_from_untracked()` /
  `item_span_snapped_untracked()` so container-owner snapshots do not register
  scroll offset dependencies.
- `src/fast/focus.rs`, `src/fast/mod.rs`, `src/fast/dependencies.rs`,
  `src/fast/retained.rs`, `src/fast/splice.rs`, `src/fast/a11y.rs`,
  `src/fast/layers/invalidate.rs`, `src/fast/layers/reuse.rs`, `src/window.rs`,
  `src/elements/div.rs` (marklore): record focus queries (`is_focused`,
  `contains_focused`, `within_focused`, `Window::focused`, `context_stack`,
  `available_actions`) as `FocusReads` in `RenderDependencies` and replace
  `Window::focus` / `Window::blur` / post-focus-listener `self.refresh()` with
  `fast::focus::invalidate(self)` so focus moves on a rendered window with a
  prior focus mark the window dirty without setting `refreshing = true`,
  rebuilding only retained subtrees, spliced views, and scroll layers whose
  recorded focus reads changed while preserving `DispatchTree`, `next_frame.focus`,
  accessibility focus, `PlatformInputHandler`, and `on_focus`/`on_blur` listener
  semantics. Full `refresh()` is preserved when view retention is off, no
  retained frame exists yet, or `rendered_frame.focus` is `None` (and on window
  activation / input modality changes).
- `src/fast/retained.rs` `warn_of_duplicates` (marklore, debug builds only): logs
  once each id that several views or cached views of one frame share; none of
  them can be kept for the next frame.
- `src/fast/text.rs`, `src/text_system.rs`, `src/text_system/line_layout.rs`,
  `src/gpui.rs` (marklore): share `LineShaping` via `Arc` and expose
  `WindowTextSystem::background_shaper` (`BackgroundTextShaper`) to pre-shape
  upcoming lines off the UI thread into `RecentShapes` (generation capacity
  `32 * 1024` glyphs) and to rasterize their glyphs there too, into
  `PrerasterCache` (at most 3072 bitmaps or 3 MiB).
- `src/window.rs` (marklore): add `Window::current_frame_hitboxes` and
  `Window::mouse_hit_test_hover_ids` so `NoteHoverOverlay` resolves hovered
  elements and their live bounds/masks directly from the presented frame's
  hitboxes.
- `src/platform.rs`, `src/window.rs`, `src/app.rs`, `src/scene.rs`,
  `src/fast/dynamic_textures.rs`, `src/fast/layers/lists.rs`,
  `src/fast/layers/overlay.rs`, `src/fast/layers/paint.rs`,
  `src/fast/layers/record.rs`, `src/fast/layers/scene.rs`,
  `src/fast/layers/tiles.rs`, `src/fast/retained.rs`,
  `src/fast/rounded_clip_scene.rs` (marklore): animated image scheduling
  (`paint_animated_image`, `next_animated_image_frame`, `should_reduce_motion`,
  `on_reduce_motion_changed`, dynamic texture animation flags), plus the
  demand-driven `AnimatedImageSource` / `AnimatedImageFrame` /
  `AnimatedImageStep` interface (`Window::paint_animated_image_source`,
  `App`/`Window::{drop_animated_image, prune_animated_image_frames}`,
  `AnimatedImageStep::retain`, explicit `shown` flag on `frame_uploaded`,
  explicitly invalidatable weak sources, shared still/animated invalidation
  for list rows (per-row, rebuilding `record.content` to keep untouched rows),
  plain scrolling layer records, and retained subtrees,
  per-window versioned atlas confirmations and incremental byte totals
  (`frame_uploaded`, `frame_removed`, `atlas_bytes_changed`, `request_pixels`),
  `retention_epoch`-gated sweeping,
  safe tile replacement before removing the old tile,
  `image_decode_waiters` for per-window subscriptions, per-picture deadlines
  and placement sizes, scene paint order for advancing animated sources in
  `advance_image_animations_at` (instead of `FxHashMap` bucket order),
  cumulative `ImageTimeline` lookup, and atlas resolution
  after scene/row/composition/popup replay (`Scene::resolved_primitive`). The
  `test-support` row capture uses the list recorder and compositor, and
  `has_picture_row` covers both list rows and plain scrolling layer records.
  Also exposes `test-support` `Window::anim_atlas_upload_count` and
  `Window::clear_anim_atlas_for_test`).
- `src/platform.rs`, `src/window.rs`, `src/text_system.rs`,
  `src/text_system/line_layout.rs`, `src/fast/text.rs` (marklore, `test-support`
  only): `Window::mem_stats()` (`WindowMemStats`) reporting retained records,
  element states, `RecentShapes` entries/bytes, `LineLayoutCache` entries, plus
  platform atlas, GPU, and text stats.
- `src/svg_renderer.rs` (`MAX_OWNED_FONT_BYTES = 0`, single `fontdb`,
  `ParsedSvg::size()`, `parse_svg_without_file_images()`, marklore): keeps
  system fonts resolved via `usvg::fontdb`'s lazy `Source::File` instead of
  copying up to 64 MiB of font files into the Rust heap, builds
  `enriched_fontdb` directly instead of keeping a duplicate global
  `SYSTEM_FONT_DB` clone, and exposes SVG intrinsic size and file-image-stripped
  parsing.
- `src/platform.rs`, `src/text_system.rs`, `src/window.rs`, `src/fast/glyphs.rs`,
  `src/fast/text.rs` (`rasterize_glyph_with_bounds`, marklore): one platform call
  gives a glyph's bounds and its bitmap, which DirectWrite overrides to analyse
  the glyph run once. The default hands back the bitmap only when it is as large
  as the bounds: CoreText draws a glyph with a subpixel offset one pixel wider,
  and using the bounds as its size would shear it.
- `src/window.rs` `Window::display_changed` (marklore): returns at once when the
  window is no longer in `App::windows`. macOS delivers a screen change after
  the window update that caused it, so a window closed in that update (at quit)
  is gone by then, and the update logged "window not found" as an error.

- `src/fast/retained.rs`, `src/fast/splice.rs` (upstream #304, merged after
  79323c8): of two subtrees with one id the first keeps its entry until the
  frame ends, and only then is it marked as not to be drawn again; a copy that
  is undone no longer leaves that mark, or a wrong entry, behind. Drop it when
  the crates move to an upstream main that has it.
- `src/window.rs` `Window::painted_quads`, `Window::painted_underlines`
  (marklore, tests only): also give what is drawn inside rounded clips, which
  has a scene of its own; a test that counted only the root took a drawn table
  or picture for a missing one.
- `src/elements/div.rs` `ScrollHandle::own_wheel`, `src/elements/list.rs`
  `ListState::own_wheel` (marklore): the element's own wheel listener hands the
  event to the application's handler (`fast/page_wheel.rs` `WheelOwner`) and
  moves nothing itself. Before, whatever the application left unused (a
  sideways or slanting event) moved the element beneath it, and nobody was
  told; and a listener of the application's own beside the element's came
  before those of the boxes in it, so the outer of two boxes moved
  (`smooth_scroll.rs` `SmoothWheel`).
- `src/app.rs` `App::on_entity_release` (marklore): `observe_release` for a
  caller that knows the entity by its id alone, so what is kept for a view can
  go with the view.

## Dropped in the 0.1.24 rebase

Upstream does these itself now:

- `gpui-fast-d3d11`: the pool of unreferenced atlas textures and the staging
  upload of colour tiles (upstream #288; without our `IDXGIDevice3::Trim()`),
  and the reuse of clip textures (#281).
- `gpui-fast-windows`: `kern` on by default (`DEFAULT_FEATURES`), the custom font
  collection in fallbacks, and the guard for destroyed windows
  (`src/fast/teardown.rs`).
- `gpui-fast`: file drops after a key press, a content change taken for a scroll
  (#282), and the checks of nested records in a splice (#257, #274, #289).

## Dropped in the 0.1.22 rebase

- `directx_renderer.rs` `build_shader_blob` (`D3DCompileFromFile` fix): dropped
  because upstream `gpui-fast-d3d11 0.1.22` removed `D3DCompileFromFile` and
  embeds compiled `.cso` blobs via `include_bytes!` (our `gpui_runtime_shaders`
  fallback in `build.rs` + `directx_renderer.rs` still handles non-Windows
  runtime compilation when `src/fast/dxbc/source.hlsl` diverges).
- `fast/frame.rs` `draw_scene` (quad depth viewport after `restore_upload` in
  `rounded_clip` groups): dropped because upstream `gpui-fast-d3d11 0.1.22`
  fixed this in `src/fast/frame.rs:253-294` by resetting quad depth range
  `(0.0, 1.0)` on restore.

## ondine-compiler 0.0.3 (MIT, wevm/ondine)

- Source: `crates/compiler` of `wevm/ondine` at commit 6a1586e (the 0.0.3
  release, the same version Electron's `ondine` package draws with).
  `src/` is copied unchanged except replacing the Windows user-folder test path
  in `src/util/url.rs`'s inline test table with `C:\Temp\file.txt`; `tests/` is
  left out.
- `Cargo.toml`: the package is named `ondine-compiler` (library
  `ondine_compiler`) instead of `compiler`; the workspace-inherited fields are
  written out (edition 2024, MIT, version 0.0.3, publish false); the
  `rust-version` pin, the workspace lint table and the `insta`
  dev-dependency are dropped; the crate's own tests and doctests are off
  (`test = false`), as they read fixtures from upstream's `tests/` and `test/`
  folders. Features are upstream's, default `all` (every diagram type, as
  Electron's `all` WebAssembly module).
- `LICENSE`: upstream's MIT text.
