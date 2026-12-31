# Marklore Workspace Guide

Local-first Markdown notebook desktop app built in Rust and vendored GPUI (`gpui-fast`).

## Layout & References

- `crates/`: Rust workspace crates (crate roles and dependency layers: `ARCHITECTURE.md#Map`)
- `vendor/`: patched third-party crates (`gpui-fast*`, `ondine-compiler`; `vendor/PATCHES.md`)
- `scripts/`: architecture, design, i18n checks, shrink-only baselines, and `scripts/git-hooks/` (`pre-commit`, `pre-merge-commit`, `commit-msg`, `pre-push`)
- `tests/`, `installer/`, `assets/`, `docs/`: integration fixtures, packaging, and project docs
- References: `ARCHITECTURE.md` (layers, owners, side effects, budgets), `GPUI_RULES.md` (GPUI idioms), `DESIGN.md` (chrome tokens)

## Commands

- Everything a branch passes before merge: `bash scripts/check.sh` (tests of every crate, shot tests, the Windows build with the disk-write and lock lints, architecture checks and self-test, design lint, shrink-only baselines vs `origin/main`). Single steps:
- Core & gate unit/audit tests (core includes the strict i18n check): `cargo test -q -p marklore-core` / `cargo test -q -p marklore-gate`
- Every compile error of every crate at once, tests included: `bash scripts/check.sh --only check` (on GitHub: `ci.yml` with scope `check`)
- Windows gate check, disk-write and lock lints:
  `cargo xwin check --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate`
  `cargo xwin clippy -q --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate -- -A clippy::all -D clippy::disallowed_methods -D clippy::await_holding_lock`
- Mechanical checks: `bash scripts/arch-check.sh` (`scripts/arch-check-selftest.sh`), `bash scripts/design-lint.sh`, `bash scripts/i18n-check.sh --strict`
- Local git hooks (`scripts/git-hooks/`): `git config core.hooksPath scripts/git-hooks` and `git config guard.kit <path to commit-guard.sh>` (set per clone, never committed; every commit and push is refused when `guard.kit` is unset or missing; local banned patterns: `git config --add marklore.bannedPattern '<ERE>'`)

## Mechanism Owners

<!-- OWNERS -->
| id | owner | answers |
|---|---|---|
| win-prefix | `crates/marklore-core/src/paths.rs` | Whether a path starts with a Windows verbatim prefix (`\\?\`, `//?/`), the path without it (`strip_verbatim_prefix`, `strip_verbatim_path`), and whether two path spellings name the same file or lie in a folder (`PathKey`, `same_file_path`, `path_is_same_or_under`) |
| lock-retry | `crates/marklore-core/src/library.rs` | How a note is saved and when a sharing or lock error (`32`/`33`) is retried (`save_note*`, `retry_on_lock*`) |
| frontmatter | `crates/marklore-core/src/properties.rs` | Where a note's YAML front matter (`---`) begins and ends, and what its properties are (`split_front`, `split_frontmatter_block`, `read_properties`) |
| local-time | `crates/marklore-core/src/localtime.rs` | What the system's local time and UTC offset are (`LocalTime::now`) |
| heading-outline | `crates/marklore-core/src/slug.rs`, `crates/marklore-core/src/outline.rs` | What slug a heading gets and what outline a document has (`heading_slug`) |
| html-targets | `crates/marklore-core/src/htmltarget.rs` | Which names of an HTML element a link can lead to, and the `id` it has in an exported page (`visit_html_targets`, `HtmlTargets`, `TargetLines`, `HtmlAnchorSet`) |
| treeops | `crates/marklore-core/src/treeops/mod.rs`, `crates/marklore-core/src/treeops/fs_io.rs` | How tree files are created, renamed, moved, trashed, rewritten, and undone atomically |
| note-names | `crates/marklore-core/src/treeops/naming.rs` | Which file names are notes and what a note's title is from its name (`is_markdown_path`, `is_note_file`, `base_name`) |
| index-names | `crates/marklore-core/src/treeops/index_text.rs` | Which names an index page may have and which file is a folder's index (`is_index_name`, `find_index_name`, `find_index_file`, `starter_index_name_for`) |
| index-list | `crates/marklore-core/src/index_list.rs` | What an index page lists, which file an entry means, and every change to its text (`scan_index`, `FolderNames`, `folder_entry`, `move_entry`, `insert_entry`, `remove_entry`, `retitle_entry`) |
| moved-paths | `crates/marklore-core/src/treeops/link_rewrite.rs` | Which paths go along when a file or folder moves or goes to the recycle bin (`CaseTwins`) |
| line-ends | `crates/marklore-core/src/treeops/link_rewrite.rs` | Which line end each line of a note keeps when links, a name, or an index entry change (`change_lines`) |
| markdown-rw | `crates/marklore-core/src/model.rs`, `crates/marklore-core/src/read.rs`, `crates/marklore-core/src/write.rs`, `crates/marklore-core/src/cell.rs` | What blocks and inlines a Markdown note parses to and writes back byte for byte |
| source-map | `crates/marklore-core/src/srcmap.rs` | Where the text a note shows stands in its source (`block_source_ranges`, `map_block`) |
| link-target | `crates/marklore-core/src/linktarget.rs` | Where a link points: decoding, anchor, and whether it is relative, absolute, a share, or no file (`LinkTarget`) |
| html-export | `crates/marklore-core/src/export.rs`, `crates/marklore-core/src/export_html.rs` | What sanitized HTML a note exports to |
| tree-write-queue | `crates/marklore-gate/src/treedialogs/queue.rs` | In what order gate note, tree, and asset writes run (`TreeOpJob`) |
| shell-state | `crates/marklore-gate/src/shell.rs` | What window-level tabs, docks, toasts, and tree-operation undo state are open (`Shell`) |
| editor-state | `crates/marklore-gate/src/editor.rs`, `crates/marklore-gate/src/editor_savebase.rs` | What document, view state, `dirty`/`doc_rev` values, and `SaveBaseline` an open note holds |
| mode-state | `crates/marklore-gate/src/modes.rs` | Which pane a split targets and what Source-pane revision is synced (`ModeState`) |
| settings-session | `crates/marklore-gate/src/settings.rs`, `crates/marklore-gate/src/ai_settings.rs`, `crates/marklore-gate/src/session.rs` | What app settings, AI settings, and window session state are saved and loaded |
| desktop-io | `crates/marklore-gate/src/desktop.rs`, `crates/marklore-gate/src/desktop_handoff.rs`, `crates/marklore-gate/src/desktop_portable.rs`, `crates/marklore-gate/src/desktop_tray.rs` | How single-instance handoff, portable mode, file associations, and the tray behave |
| data-dir | `crates/marklore-core/src/data_dir.rs` | Which data folder desktop and headless MCP use and what startup block message to show |
| note-images | `crates/marklore-core/src/note_images.rs` | Which pictures a note references, with their lines (`note_images`) |
| ai-access | `crates/marklore-ai/src/library.rs` | Which files an AI may read, notes and pictures alike (`Access::holds`) |
| raster-cache | `crates/marklore-gate/src/raster_cache.rs` | Which cached image or diagram raster matches the current version |
| chrome-tokens | `crates/marklore-gate/src/theme.rs`, `crates/marklore-gate/src/shell_style.rs`, `crates/marklore-gate/src/icons.rs` | What color, spacing, radius, elevation, motion token, or icon the chrome uses |
| block-drawing | `crates/marklore-gate/src/blockdraw.rs` | How a note's lists, quotes, folds, columns, formulas and footnotes are drawn, in the editor, previews and the review alike (`render_block`); each place implements `BlockHost` for what differs |
| overlays-dialogs | `crates/marklore-gate/src/dialog.rs`, `crates/marklore-gate/src/floating.rs`, `crates/marklore-gate/src/tooltip.rs`, `crates/marklore-gate/src/ctxmenu.rs` | How modal frames, anchored popovers, tooltips, and context menus open and close |
| i18n | `crates/marklore-core/src/i18n.rs`, `crates/marklore-core/locales/en.tsv` | What localized text a UI key resolves to |
| input-drag | `crates/marklore-gate/src/input_drag.rs` | How text field and list drag selection past an edge starts, moves, and stops (`EDGE_INSET`, `edge_overshoot`, `step`, `step_list_edge`), and single-line caret reveal |
| utf16 | `crates/marklore-core/src/utf16.rs` | How UTF-8 byte offsets/ranges convert to and from UTF-16 code-unit offsets/ranges and clamp to a valid slice range (`clamp_range`, `utf16_len`, `byte_to_utf16`, `utf16_to_byte`, `range_to_utf16`, `range_from_utf16`) |
| buf-ime | `crates/marklore-gate/src/bufime.rs` | How multi-line `Buffer` fields (`SourceView`, `MathInput`, `TemplateInput`) handle IME line ranges, selection, candidate bounds, point hit-testing, and composition commit/cancel (`BufIme`) |
| wheel | `crates/marklore-gate/src/smooth_scroll.rs` | Which way a turn of the wheel or a touchpad gesture goes, whether it is used, how far it moves and that the view is told once (`SmoothWheel`, `wheel_for_handle`, `wheel_for_list`, `wheel_for_scroller`, `wheel_for_strip`, `scroll_sideways`, `note_view_scroll`, `after_own_move`), and which action a turn with Ctrl makes (`wheel_px`, `wheel_dy`, `CtrlWheel`, `ctrl_wheel_action`, `on_ctrl_wheel_zoom`) |
| places | `crates/marklore-core/src/places.rs` | Where headings, folds, footnote reference blocks, and HTML jump targets stand in a note's source, and the line-start table (`LineStarts`, `PlaceNode`, `PlaceNeed`) |
| words | `crates/marklore-gate/src/words.rs` | Which word a double click selects, where Ctrl+arrows stop, and what one visible character step takes (`word_at`, `word_left`, `word_right`, `grapheme_prev`, `grapheme_next`) |
<!-- /OWNERS -->

## Changing a Shared Rule

A rule is a judgement more than one place makes (what counts as a note, where a link points, what a double click selects). Text, one view's styling, passing a parameter, or a repair that leaves the meaning alone is a small repair and needs none of this.

1. First only read, starting at what the person does: list every way in, every bypass, the old code to delete, and files other branches are changing. Look for copies under other names with `perl scripts/dup-hint.pl FILE:FUNCTION`.
2. Then change it in one place, the owner in the table above. Widen the change to every file it needs and say so. The owner hands out the finished answer, not parts to put together.
3. Delete the old entry in the same commit, or make it private. After a merge, follow one input through every way in again.
4. Prove it with a table of examples written by hand in `crates/marklore-core/tests/fixtures/rules/`, read by the tests of each crate through its real entry. At least one example must give a different answer under the wrong rule.
5. Stop and ask only if another branch holds the file, if old notes would behave differently and nobody decided that, or if something written could be lost.
6. When the same judgement is wrong a second time, stop repairing. Someone who did not write it checks the whole path from the action to the result.
