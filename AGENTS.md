# Marklore Workspace Guide

Local-first Markdown notebook desktop app built in Rust and vendored GPUI (`gpui-fast`).

## Layout & References

- `crates/`: Rust workspace crates (crate roles and dependency layers: `ARCHITECTURE.md#Map`)
- `vendor/`: patched third-party crates (`gpui-fast*`, `ondine-compiler`; `vendor/PATCHES.md`)
- `scripts/`: architecture, design, i18n checks, shrink-only baselines, and `scripts/git-hooks/` (`pre-commit`, `pre-merge-commit`, `commit-msg`, `pre-push`)
- `tests/`, `installer/`, `assets/`, `docs/`: integration fixtures, packaging, and project docs
- References: `ARCHITECTURE.md` (layers, owners, side effects, budgets), `GPUI_RULES.md` (GPUI idioms), `DESIGN.md` (chrome tokens)

## Commands

- Everything a branch passes before merge: `bash scripts/check.sh` (tests of every crate, shot tests, the Windows build with the disk-write lint, architecture checks and self-test, design lint, shrink-only baselines vs `origin/main`). Single steps:
- Core & gate unit/audit tests (core includes the strict i18n check): `cargo test -q -p marklore-core` / `cargo test -q -p marklore-gate`
- Windows gate check & disk-write lint:
  `cargo xwin check --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate`
  `cargo xwin clippy -q --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate -- -A clippy::all -D clippy::disallowed_methods`
- Mechanical checks: `bash scripts/arch-check.sh` (`scripts/arch-check-selftest.sh`), `bash scripts/design-lint.sh`, `bash scripts/i18n-check.sh --strict`
- Local git hooks (`scripts/git-hooks/`): `git config core.hooksPath scripts/git-hooks` and `git config guard.kit <path to commit-guard.sh>` (set per clone, never committed; every commit and push is refused when `guard.kit` is unset or missing; local banned patterns: `git config --add marklore.bannedPattern '<ERE>'`)

## Mechanism Owners

<!-- OWNERS -->
| id | owner | owns |
|---|---|---|
| win-prefix | `crates/marklore-core/src/paths.rs` | Windows verbatim (`\\?\`, `//?/`) prefix stripping (`strip_verbatim_prefix`, `strip_verbatim_path`) |
| lock-retry | `crates/marklore-core/src/library.rs` | Note save channel and Windows sharing/lock-violation (`32`/`33`) retry loops (`save_note*`, `retry_on_lock*`) |
| frontmatter | `crates/marklore-core/src/properties.rs` | YAML frontmatter fence (`---`) splitting and property parsing; where a note's front matter begins and ends (`split_front`, `split_frontmatter_block`, `read_properties`) |
| local-time | `crates/marklore-core/src/localtime.rs` | System local-time and UTC-offset reader (`LocalTime::now`) |
| heading-outline | `crates/marklore-core/src/slug.rs`, `crates/marklore-core/src/outline.rs` | Heading slug generation and document outline extraction |
| treeops | `crates/marklore-core/src/treeops/mod.rs`, `crates/marklore-core/src/treeops/fs_io.rs` | Core atomic tree create, rename, move, trash, link-rewrite, and undo operations |
| note-names | `crates/marklore-core/src/treeops/naming.rs` | Which file names are notes (`is_markdown_path`, `is_note_file`) and a note's title from its name (`base_name`) |
| index-names | `crates/marklore-core/src/treeops/index_text.rs` | The names an index page may have, and which file is a folder's index (`is_index_name`, `find_index_name`, `find_index_file`, `starter_index_name_for`) |
| index-list | `crates/marklore-core/src/index_list.rs` | What an index page lists and every change to its text: entries, levels, titles, addresses, folders, and which file an entry means (`scan_index`, `FolderNames`, `folder_entry`, `move_entry`, `insert_entry`, `remove_entry`, `retitle_entry`) |
| moved-paths | `crates/marklore-core/src/treeops/link_rewrite.rs` | Which paths go along when a file or folder moves or goes to the recycle bin (`CaseTwins`) |
| line-ends | `crates/marklore-core/src/treeops/link_rewrite.rs` | Which line end each line of a note keeps when links, a name or an index entry in it change (`change_lines`) |
| markdown-rw | `crates/marklore-core/src/model.rs`, `crates/marklore-core/src/read.rs`, `crates/marklore-core/src/write.rs`, `crates/marklore-core/src/cell.rs` | Markdown document model, parser, and byte-round-trip writers |
| source-map | `crates/marklore-core/src/srcmap.rs` | Where the text a note shows stands in its source: block ranges and the source bytes of each character (`block_source_ranges`, `map_block`) |
| link-target | `crates/marklore-core/src/linktarget.rs` | Where a link points: decoding, anchor, and whether it is relative, absolute, a share or no file (`LinkTarget`) |
| html-export | `crates/marklore-core/src/export.rs`, `crates/marklore-core/src/export_html.rs` | HTML export pipeline and sanitizer |
| tree-write-queue | `crates/marklore-gate/src/treedialogs/queue.rs` | Serialized `TreeOpJob` queue for gate note, tree, and asset writes |
| shell-state | `crates/marklore-gate/src/shell.rs` | Window-level tabs, docks, toasts, and tree-operation undo state (`Shell`) |
| editor-state | `crates/marklore-gate/src/editor.rs`, `crates/marklore-gate/src/editor_savebase.rs` | Open-note document, view state, `dirty`/`doc_rev` writers, and `SaveBaseline` |
| mode-state | `crates/marklore-gate/src/modes.rs` | Split target pane and Source-pane sync revision state (`ModeState`) |
| settings-session | `crates/marklore-gate/src/settings.rs`, `crates/marklore-gate/src/ai_settings.rs`, `crates/marklore-gate/src/session.rs` | App settings, AI settings, and window session persistence |
| desktop-io | `crates/marklore-gate/src/desktop.rs`, `crates/marklore-gate/src/desktop_handoff.rs`, `crates/marklore-gate/src/desktop_portable.rs`, `crates/marklore-gate/src/desktop_tray.rs` | Single-instance pipe and handoff protocol, portable adapter, file associations, and tray |
| data-dir | `crates/marklore-core/src/data_dir.rs` | Shared data-folder resolution, portable mode, and startup block messages for desktop and headless MCP |
| note-images | `crates/marklore-core/src/note_images.rs` | Finding the pictures of a note, with their lines, in its document model (`note_images`) |
| ai-access | `crates/marklore-ai/src/library.rs` | Which files an AI may read, notes and pictures alike (`Access::holds`) |
| raster-cache | `crates/marklore-gate/src/raster_cache.rs` | Versioned image and diagram raster cache |
| chrome-tokens | `crates/marklore-gate/src/theme.rs`, `crates/marklore-gate/src/shell_style.rs`, `crates/marklore-gate/src/icons.rs` | Chrome color palette, spacing/radius/elevation/motion tokens, and icons |
| overlays-dialogs | `crates/marklore-gate/src/dialog.rs`, `crates/marklore-gate/src/floating.rs`, `crates/marklore-gate/src/tooltip.rs`, `crates/marklore-gate/src/ctxmenu.rs` | Modal frames, anchored popovers, tooltips, and context menus |
| i18n | `crates/marklore-core/src/i18n.rs`, `crates/marklore-core/locales/en.tsv` | UI localization helpers and English translation table |
| input-drag | `crates/marklore-gate/src/input_drag.rs` | Text field drag selection, edge scrolling and single-line caret reveal |
<!-- /OWNERS -->
