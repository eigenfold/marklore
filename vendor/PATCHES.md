# Vendored crates and their patches

## gpui-fast-d3d11 0.1.22 (Apache-2.0, longbridge/gpui-fast)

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
- `src/directx_renderer.rs`, `src/present_stats.rs`, `src/gpui_d3d11.rs`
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
  `last_present_count` for `MARKLORE_FRAME_LOG=1`.
- `src/window_theme.rs`, `src/directx_renderer.rs`, `src/fast/partial.rs`,
  `src/gpui_d3d11.rs` (marklore, re-exported by `gpui-fast-windows`):
  `window_theme::set` stores the theme clear colour and appearance override so
  opaque DirectX clear colour, initial `hbrBackground` brush, and DWM dark
  titlebar attribute match the app theme before opening and when switching
  themes at run time, preventing a white/light flash in dark mode.
- `src/directx_atlas.rs`, `src/directx_renderer.rs` `present` (marklore):
  pools unreferenced shared atlas textures per kind in `DirectXAtlasTextures`
  (up to 8 polychrome / 4 monochrome textures <= 32 MiB, skipping dedicated
  textures) for in-place reuse across tab switches instead of repeating
  `CreateTexture2D`, uploads polychrome atlas tiles via a reusable
  `D3D11_USAGE_STAGING` strip texture (`Map` + `CopySubresourceRegion`) instead
  of `UpdateSubresource` so Intel UMD does not accumulate driver staging
  allocations in GPU shared memory (keeping monochrome/subpixel glyph uploads
  on `UpdateSubresource`), and unbinds SRV + `device_context.Flush()` +
  `IDXGIDevice3::Trim()` on overflow.
- `src/fast/rounded_clip.rs` `Masks::clip_view` (marklore): caches dynamic
  `D3D11_USAGE_DYNAMIC` clip-geometry textures keyed by stack depth instead of
  recreating a new immutable `ID3D11Texture2D` on every clipped draw call.
- `src/directx_renderer.rs` `present_to_image` (marklore, `test-support` only):
  runs the real `DirectXRenderer::draw` path (latency waitable, `partial::draw`
  or full `render`, backbuffer readback before flip, and `swap_chain.Present`)
  for hidden scripted checks without showing or activating the window.
- `src/directx_atlas.rs`, `src/directx_renderer.rs`,
  `src/fast/dynamic_textures.rs`, `src/fast/layers/tile_cache.rs` (marklore,
  `test-support` only): read-only `mem_stats()` / `gpu_mem_stats()` getters
  reporting DirectX atlas texture counts/bytes, dynamic texture bytes, and
  scroll-layer tile cache bytes.

## gpui-fast-windows 0.1.22 (Apache-2.0, longbridge/gpui-fast)

- `src/gpui_windows.rs` (marklore): re-exports `gpui_d3d11::{present_stats,
  window_theme}` (under `feature = "d3d11"`) and `SaveOverwriteInfo` /
  `take_save_dialog_overwrite` so downstream callers keep stable imports.
- `src/window.rs` `render_to_image` and `present_to_image` (marklore,
  `test-support` only, used by the gate's scripted runs): a window that is
  never shown gets no `WM_SIZE`, so its render target stays 1×1 and the
  read-back frame is one pixel; the patch sizes the renderer to the window's
  logical size times its scale first and forwards `present_to_image` to the
  D3D11 renderer.
- `src/direct_write.rs` `apply_font_features` (marklore): adds `kern=1`
  by default alongside `liga`/`clig`/`calt` (respecting an explicit `kern=0`),
  because DirectWrite disables default kerning when an `IDWriteTypography`
  only specifies ligature features.
- `src/direct_write.rs` `recommended_rendering_mode_for_scale` + `gpui-fast`
  `PlatformTextSystem::recommended_rendering_mode_for_scale` (marklore): selects
  grayscale antialiasing at display scale >= 2.0 and ClearType subpixel below
  2.0 when `TextRenderingMode::PlatformDefault` is active.
- `src/fast/custom_fallback.rs`, `src/fast/font_fallback.rs` (marklore):
  `generate_font_fallbacks` checks the in-memory `custom_font_collection`
  before `system_font_collection` and passes it to
  `IDWriteFontFallbackBuilder::AddMapping` so bundled fallback families (such
  as `"Marklore Serif SC"`) resolve from the custom collection.
- `src/direct_write.rs` `rendering_mode` (marklore): glyphs are rasterised in
  `NATURAL_SYMMETRIC` mode with grid fitting off, instead of the font's
  recommended mode (hinted GDI modes for Microsoft YaHei UI looked thin and
  grainy). `MARKLORE_DW_MODE` (recommended / natural / gdi_natural /
  gdi_classic) and `MARKLORE_DW_GRID` (on / recommended) bring the old choices
  back for comparisons.
- `src/direct_write.rs` `system_font_rendering_params` (marklore, moved from
  `directx_renderer.rs` `get_font_info` in 0.1.22): enhanced contrast is fixed
  at 2.2 for grayscale and ClearType text instead of the system's value.
- `src/direct_write.rs` `force_emoji_presentation` (marklore): a cluster that
  asks for emoji presentation (a character followed by U+FE0F or U+20E3, with
  its modifiers and U+200D joins) is given to `Segoe UI Emoji`. DirectWrite
  kept it in the first font that had all its characters, so keycaps drew a
  monochrome frame apart from the digit, and U+00A9 + U+FE0F stayed a text glyph.
  `MARKLORE_DW_CONTRAST` (a number, or `system`) and `MARKLORE_DW_GAMMA`
  override it for comparisons.
- `src/direct_write.rs` `layout_line` (marklore): cache `IDWriteTextFormat1`
  by `(FontId, font_size, tab_interval)`, defer `GetLineMetrics` past `Draw` on
  multi-run lines whose fonts share identical design metrics, and run cached
  shaping under a shared read lock (`self.state.read()`) so off-thread
  pre-shaping runs concurrently with UI-thread text shaping and glyph
  rasterization.
- `src/direct_write.rs` `add_font_files` + `gpui-fast`
  `PlatformTextSystem::add_font_files` / `TextSystem::add_font_files` (marklore):
  registers prepared `.ttf` fonts from disk via `CreateFontFileReference` and
  clears `font_to_font_id` + `text_formats` on registration so reading/UI fonts
  are memory-mapped lazily instead of held in DirectWrite private memory.
- `src/direct_write.rs`, `src/window.rs`, `src/graphics.rs` (marklore,
  `test-support` only): exposes DirectWrite `mem_stats()` and forwards window
  `gpu_mem_stats()` / `present_to_image()`.
- `src/window.rs` `resize` (marklore): `SetWindowPos` adds `SWP_NOACTIVATE |
  SWP_NOZORDER` to `SWP_NOMOVE`, so resizing never activates or raises the
  window. Upstream's call activated it: a hidden `--script` window that ran
  `resize` became the foreground window and took the user's keystrokes.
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
- `src/events.rs` (marklore): `WM_MOUSEWHEEL` deltas that are not a multiple
  of `WHEEL_DELTA` (precision touchpads) are reported as
  `ScrollDelta::Pixels` (100/3 px a line, as Chromium), whole notches still
  as `Lines`, so the gate smooths touchpad input as Electron does.
- `src/window.rs`, `src/events.rs` (marklore): `WM_DESTROY` marks the window
  destroyed (`fast_teardown`); GPUI removes it only on a later turn, so frames
  drawn and placement read in between are skipped instead of logging
  invalid-handle errors when a window closes. A window the user closed is
  already destroyed when GPUI drops it, so the drop no longer hides, revokes or
  destroys it again; the drop target is revoked on `WM_DESTROY` for both ways
  of closing.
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
  (`take_save_dialog_overwrite`) with an explicit confirmation prompt so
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

## gpui-fast 0.1.22 (Apache-2.0, longbridge/gpui-fast)

- `src/elements/list.rs` (`quiet.md` 0007 `list-scroll-estimates`): adds
  `ListState::estimated_scroll_metrics`, `ListState::scroll_to_estimated_offset`,
  and `StateInner::average_item_height` so a scrollbar can size and drag its
  thumb across lazily measured variable-height items by estimating unrendered
  items from the mean measured height.
- `src/elements/list.rs` (`quiet.md` 0081 `list-set-overdraw`): adds
  `ListState::set_overdraw` so the editor can drop off-screen overdraw to zero
  while dragging the scrollbar thumb and restore it when settled.
- `src/elements/list.rs` (marklore): `ListState::scroll_by_as_wheel` scrolls as
  the list's wheel listener does (notes the scroll for the scroll layer,
  notifies the view), so a smooth-scroll frame is taken for one that only
  scrolled and the layer's rows are composited instead of painted again.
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
  `ListState::scroll_delta_from` (plus `O(log N)` seek in
  `scroll_to_estimated_offset` when all items have hints/measurements);
  idle measurement walks `fast_unrendered.0` up to `IDLE_HINT_REFINE_LIMIT`
  (256) items so small hinted lists still refine to exact layout heights while
  larger lists only idle-measure items with unknown height (`unknown_count`),
  and width changes preserve `size_hint` when idle measurement is enabled.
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
- `src/window.rs` (`dispatch_event`, marklore): `FileDropEvent::Entered`,
  `Pending`, and `Submit` switch `last_input_modality` to
  `InputModality::Mouse` (matching the `MouseMove`/`MouseUp` events they
  translate into), so OS file drops still hit `div::on_drop` targets after
  keyboard input instead of being suppressed by `last_input_was_keyboard()`.
- `src/text_system/line_layout.rs` (`compute_wrap_boundaries`, marklore): skips
  overflow breaks on ASCII spaces (`' '`), so a broken word followed by a space
  keeps the space hanging at the end of its line instead of starting the next
  line with a space.
- `src/text_system/line_layout.rs` (`closest_index_for_x`, marklore): compares
  against the final cluster's midpoint using `self.width` regardless of byte
  length instead of only when `self.len == 1`, so multi-byte final characters
  (CJK, emoji) hit their start on the left half and end on the right half.
- `src/fast/layers/invalidate.rs` (`scrolled`, marklore): only treat a
  container's version mismatch as a scroll when `source` is
  `ScrollSource::Handle(_)`, so `ListState::remeasure_items` / `splice` on an
  unscrolled list does not falsely count as scrolling and promote a scroll
  layer (avoiding a full 2-viewport overscan repaint on keystroke 2).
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
  caret-reveal scroll); use `LIST_OVERSCAN_VIEWPORTS = 1.0`, cap offscreen
  overscan prepaint to `OVERSCAN_PREPAINT_BUDGET = 1.5 ms` nearest-first
  (shared with `List::prepaint` across visible+overscan, walking the scroll
  direction first and persisting overscan measurements into `StateInner::items`),
  skip dead tile-hashing/overlay splitting on replayed list layers
  (`insert_layer` replays `Row::whole_part` directly without tile textures),
  cap hidden overscan painting in `end_paint_list` to
  `OVERSCAN_PREPAINT_BUDGET`, and prioritize unmeasured items within
  `IDLE_LOOKAHEAD_VIEWPORTS = 1.0` around the viewport nearest-first in `1.5 ms`
  idle frames (`has_idle_lookahead`).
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
- `src/fast/splice.rs` (marklore): check `offset_read_changed`,
  `hover_dependencies`, `dirty_subtrees`, and `dependencies` in
  `Window::nested_record_needs_rebuild` inside `splice_layout` and
  `splice_cached` so retained sibling overlays (such as `NoteHoverOverlay` and
  `ImageOverlayView`) rebuild alongside list scroll changes instead of replaying
  stale pre-scroll frames.
- `src/fast/text.rs`, `src/text_system.rs`, `src/text_system/line_layout.rs`,
  `src/gpui.rs` (marklore): share `LineShaping` via `Arc` and expose
  `WindowTextSystem::background_shaper` (`BackgroundTextShaper`) to pre-shape
  upcoming lines off the UI thread into `RecentShapes` (generation capacity
  `32 * 1024` glyphs).
- `src/window.rs` (marklore): add `Window::current_frame_hitboxes` and
  `Window::mouse_hit_test_hover_ids` so `NoteHoverOverlay` resolves hovered
  elements and their live bounds/masks directly from the presented frame's
  hitboxes.
- `src/platform.rs`, `src/window.rs`, `src/app.rs`, `src/scene.rs`,
  `src/fast/dynamic_textures.rs`, `src/fast/layers/overlay.rs`,
  `src/fast/layers/scene.rs`, `src/fast/layers/tiles.rs`,
  `src/fast/rounded_clip_scene.rs` (marklore): animated image scheduling
  (`paint_animated_image`, `next_animated_image_frame`, `should_reduce_motion`,
  `on_reduce_motion_changed`, dynamic texture animation flags).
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
