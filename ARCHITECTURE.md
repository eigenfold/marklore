# Architecture

Rules for code in this repository, checked by `bash scripts/arch-check.sh` (baseline `scripts/arch-baseline.txt`, may only shrink). How to talk to GPUI: `GPUI_RULES.md`. Visual numbers: `DESIGN.md`. Process for applying these rules: the `engineering-practice` skill, `references/architecture-md.md`.

## Map

- `crates/marklore-core`: notes, Markdown model and writer, library tree, links and backlinks, tree operations (`treeops.rs`), UTF-16 offset conversion (`utf16.rs`), properties, export. No UI.
- `crates/marklore-index`: search index. `crates/marklore-ai`: AI store, MCP server, proposals and marks. `crates/marklore-math`: formula helpers. No UI.
- `crates/marklore-gate`: the GPUI app (shell, editor, panes, dialogs, settings, script runner for tests).
- `vendor/`: patched third-party code (GPUI fork, diagram compiler); changes listed in `vendor/PATCHES.md`.

<!-- arch-map: drawn by scripts/arch-map.pl from the Cargo manifests; change those and run it with --write -->
```mermaid
flowchart TB
    marklore_ai["marklore-ai"]
    marklore_core["marklore-core"]
    marklore_gate["marklore-gate"]
    marklore_index["marklore-index"]
    marklore_math["marklore-math"]
    subgraph vendor["vendor/ (vendor/PATCHES.md)"]
        gpui_fast["gpui-fast"]
        gpui_fast_windows["gpui-fast-windows"]
        ondine_compiler["ondine-compiler"]
    end
    marklore_ai --> marklore_core
    marklore_ai --> marklore_index
    marklore_gate --> gpui_fast
    marklore_gate --> gpui_fast_windows
    marklore_gate --> marklore_ai
    marklore_gate --> marklore_core
    marklore_gate --> marklore_index
    marklore_gate --> marklore_math
    marklore_gate --> ondine_compiler
    marklore_index --> marklore_core
```
<!-- arch-map: end -->

Builds and checks run on GitHub Actions: `ci.yml` (tests, shot tests, the Windows build, script checks and, started by hand, the window suites of `tests/e2e/ci.sh`) and `release.yml` (installer and portable files); `docs/DIST_BUILD.md`.

## Layers

- core <- index, ai, math <- gate. Lower layers never import higher ones; nothing below `marklore-gate` depends on GPUI. (checked)
- In `marklore-gate`, `main.rs` owns the order of feature key registrations (`bind_all`). Features route bindings through `keys::bind_keys` for OS translation. `keys` does not depend on features.
- Logic that can run without a window (parsing, planning a rename, rewriting links, deciding what changed) lives in core or a gate module with no GPUI types, and is unit-tested there.
- In `marklore-gate`, `desktop_handoff.rs` owns single-instance framing, arguments, path resolution and visibility policy. `desktop.rs` owns transport and directory checks. `desktop_startup.rs` decodes file URLs and shares the handoff path resolver.

## State owners

- Every piece of mutable state has one owner; others call the owner's methods or react to its events and never write its fields.
- `Shell` owns the window-level lists (tabs, docks, toasts, the undo record of tree operations). `Editor` owns one open note's document and view state.
- `Editor` and `Shell` are too large today (files carrying their methods and their public fields: `impl-files` and `pub-fields` in `scripts/arch-baseline.txt`). Do not add to them: new state goes into a sub-component (its own struct or `Entity`) that owns it, with a small interface. (checked: `impl-files`, `pub-fields`; target in backlog T75)

## Side effects

- Notes are written only through `marklore_core::library::save_note*`; tree changes (create, rename, move, delete, link rewrites, undo) only through `marklore_core::treeops`, which writes atomically with unique temporary names and records undo before the first change. In the gate every tree write is a job in one serialized queue (see Rules (T75), Write path).
- Settings: `Settings::save`. Session: `session.rs`. Caches: their own module (`raster_cache.rs`). Desktop integration: `desktop*.rs`.
- No other UI module writes to disk. (checked: `disk:` entries; existing ones are the baseline)
- Disk, decoding and library walks run off the UI thread (`GPUI_RULES.md` 8-10).
- Render reads no disk. What render notices (the note or the library index changed) that needs the disk goes to the background executor, and its result is applied afterwards: the broken-link check of the open note (`backlinks_status.rs`). (review; test in `backlinks_tests.rs` `render_io`)

## Invariants

- **Block identity.** Every live `doc::Entry`, `Block::Raw` (via `TransientId`), and `Block::Details` (`Fold::id`) carries a process-unique `BlockId` that is ignored by structural `PartialEq`/`Hash` and never written to disk; `Block::Raw` also carries its inner fold/code `BlockId`s directly in `RawInner` (ignored by `PartialEq`/`Hash`, never saved or copied into `Slot`s), so undo history preserves them without side tables and drops them when evicted. Reader view state (code open/wrap, diagram zoom/scroll/width, HTML fold overrides keyed solely by inner `BlockId`, open raw block editor, table sort) follows its block automatically. Each source edit gives `edit::replace_source` its range and replacement. Whole texts use the common prefix and suffix. Unchanged spans keep their IDs first. Native blocks, list items, columns and raw children use `doc::pair_containers` (local exact matches, unique remaining moves, then single compatible gap rewrites). Each new container pair reopens matching before leaf rewrites. A full reparse syncs `Slot` IDs only. Only `BlockSnapshot::from_entry` decides whether a snapshot can use a slot, including after reload, checking inner IDs too. `clone_fresh` assigns new IDs and clears `RawInner`.
- **Versioned derived data.** Layouts, hit maps, rename plans and caches carry the revision or epoch they were built from and are checked against the live one before use; stale ones are rebuilt or dropped, never applied to newer text. (review)
- **Animated images.** Retained operations identify a source by weak reference, never a strong reference or an atlas allocation. Resolve tiles and aggregate visible sizes after replay (including composition and popup replay). Each visible placement shares its source clock and can independently resume waiting for a decode. Count kept bytes (files, timelines, per-window atlas textures, pending CPU pixels, and prefetched frames) against the store budget and release CPU pixels once uploaded; count working bytes (active decoder canvas and resize scratch) separately without triggering eviction, releasing them when a round is kept or leaves sight. (review, `images_tests.rs`)
- **No reentrancy.** A callback never re-enters the entity that is calling it; defer with `window.defer` / `cx.defer`. (review)
- **Check, then act on the same object.** File identity is checked at the write, not only in planning. (review)
- **Round trip.** Every note reads and writes back byte for byte. (checked by `regress.sh` and `treeops-rich`)

## Rules (T75)

### Ownership

- Each piece of state has one owner struct. Others call its methods; no foreign `entity.field = ...` writes. (checked: arch-check counts public fields per owner, `pub-fields`, and writes of owned fields from other files, `foreign-write`; both only fall)
- The Editor's save baseline (saved text and the file identity it was saved as) lives in `SaveBaseline` (`editor_savebase.rs`) with private fields. `dirty` and `doc_rev` change only through Editor's writer methods in editor.rs (`set_dirty`/`mark_dirty`/`refresh_dirty`, `bump_rev`/`bump_rev_follow_shadow`). `swap_generated_index_document` (document and baseline together) acts only in a generated folder index.
- `ModeState` (modes.rs) owns the split's target pane and the Source sync state: `last_pane` changes through `set_last_pane`, `source_pending` through `mark_source_pending`, and `source_synced(rev)` clears the pending edit, its start time and records the synced revision together. `edits_pending_since` and `last_synced_doc_rev` are private.
- A confirmed tree rewrite that changes an open note's file (a move or rename of it or a folder above it, a rewrite of the note, including a folder index rewritten by a sidebar create or trash or an index edit, edited or not; an index create, recycle or restore at or above it, reported as `IndexWritten::changed` even when the index tab closed) makes that note forget its saved identity through `Editor::forget_saved_identity`, so a later save never compares against a stale one.
- Shell owns the tabs, the layout and the tree write queue (`TreeWriteQueue`).
- `TitleEditState` owns the field's entry, current row, rename attempt and the file asked for. The entry's place follows the edits of the page, and the file follows the saves and moves the program made; a lost place is never replaced by another entry. Closing and external reload protect a changed title. A tree draft contains only written page changes against the save baseline. Save As retains the original focus. Only the matching request can settle the field, by the `RenameParts` of that one attempt (`treedialogs/renames.rs`); no later code searches the text for what was done.
- A rename is one step among the undo steps of the page it was asked on (`UndoLog::mark_rename`), whether undone there, in the source pane or in the tree, and is used up only by an undo that succeeded. A retry keeps the record before it as `UndoBatch::earlier`; undo goes newest first and never writes over text it did not see.
- The lists, quotes, folds, columns, formulas and footnotes of a note are drawn in one place, `render_block` (`blockdraw.rs`), for the editor, previews and the review; what differs between them goes through `BlockHost`. (checked: arch-check `block-render` finds a function elsewhere that builds elements for several of these kinds)
- UTF-16 byte/code-unit conversions live in `marklore_core::utf16`; multi-line `Buffer` IME state, ranges, candidate bounds, and commit/cancel live in `bufime.rs` (`BufIme`, owned by `SourceView`, `MathInput`, and `TemplateInput`).

### Write path

- Every tree write in the gate (create, rename, move, trash, index page create and recycle and their undo/redo, tree index edit, repair, AI accept, asset import, queued note saves) is a `TreeOpJob` in the one serialized queue. A job runs its disk half on the background executor and applies the result on the UI thread, checking that the editor it was for is still there.
- A job that waited reads what it acts on in its turn: paths through the confirmed moves applied meanwhile (`TreeWriteQueue::remap_queued_paths`, `MovedSince`), the whole target (not only its parent), checked again under the library root holding it when the job starts. It refuses a target inside an entry trashed meanwhile (`mark_trashed_in_queue`), even where a replacement now has that path. Moves and trashes match paths by the filesystem's case rules without touching the disk on the UI thread: the worker reads, right after the write commits, which other letter-case spellings of the moved or trashed entries (and the folders above them) name distinct entries (`treeops::CaseTwins`, carried in `OpOutcome` and the queue's `MovedSince`); a spelling that differs only in letter case follows unless it was such a twin. A new-entry input stays read-only while its create waits, and becomes editable again after a refusal. A busy queue never refuses a write; it queues it.
- A link question holds the queue head until answered. A confirmation continues the same operation before later writes. A queued rename follows `MovedSince` and its original source identity through planning, renewed link questions and commit.
- An undo or redo queued behind an unsettled step reads that step's own result (`CreatedPageEffect::created`, `recycled`): a redo behind a failed recycle writes nothing.
- Core's blocking `lock_tree_writes()` is the last line of defence, not the coordination point: gate code never takes it and nothing refuses on it.
- Core's write functions (`library::save_note*`, the `treeops` creates, recycles, trashes, renames, moves, rewrites and repairs, image imports) are called from the queue (`treedialogs/queue.rs`). Calls elsewhere are the `core-write` baseline and may only fall. (checked)
- Writes that have committed finish even if the view that asked for them closes; only their apply is dropped (a created page is then reported as not linked).

### Reentrancy

- Never update or read entity B inside B's own update, directly or through a callback; GPUI panics on both (`double_lease_panic`). (review)
- Work that must touch both Shell and an Editor goes through `window.defer`/`cx.defer`, an emitted event, or the queue pump. (review)

## Budgets

- Files: at most 3,000 non-test lines. Files already over it may grow at most 60 lines in total above their baseline. (checked)
- `Editor`/`Shell`: no new files of methods, no new public fields. (checked)
- A feature that has an Electron counterpart should land near that size; a task more than twice the Electron code explains why in its report. (review)

## Reuse

- `GPUI_RULES.md` "Reference samples" and "Reuse before you add"; Markdown through the model and writer; native dialogs for files.

## Repeated findings

- A review finding that belongs to a class (race, stale state, second write path) gets a rule here or a check in `arch-check.sh` in the same change.
- The same class in two review rounds means the next task is structural (one owner, one channel, versioned data), not another point check.

## Checks

| Rule | Check |
|---|---|
| Layers | `scripts/arch-check.sh` |
| Crate map (ARCHITECTURE.md#Map matches the Cargo manifests) | `scripts/arch-check.sh` (`scripts/arch-map.pl`) |
| State owners (spread, fields, foreign writes) | `scripts/arch-check.sh` |
| Side effects (disk writes in UI code) | `scripts/arch-check.sh`, `cargo xwin clippy --profile gate --target x86_64-pc-windows-msvc --features shot -p marklore-gate -- -A clippy::all -D clippy::disallowed_methods -D clippy::await_holding_lock` |
| `unsafe` only in modules a crate root allows by name | `[workspace.lints]` in `Cargo.toml`, `crates/marklore-core/tests/arch_audit.rs` |
| Every `unsafe` block or impl has a `// SAFETY:` comment above it saying what makes it sound | `crates/marklore-core/tests/arch_audit.rs` |
| No lock held across an `await` | `clippy::await_holding_lock` in the same clippy command |
| No `dbg!`, `todo!` or `unimplemented!` left in | `crates/marklore-core/tests/arch_audit.rs` |
| File budgets | `scripts/arch-check.sh` |
| No unused code in any build, the released one included; a lint mark says why it is there | `[workspace.lints]` in `Cargo.toml` with `cargo xwin check --profile gate --target x86_64-pc-windows-msvc -p marklore-gate`, `crates/marklore-core/tests/arch_audit.rs` |
| Architecture check rules (self-test) | `scripts/arch-check-selftest.sh` |
| Round trip | `regress.sh`, `treeops-rich.sh` (merge verification) |
| Chrome literals | `scripts/design-lint.sh` |
| UI localization (ratchet + key/placeholder parity) | `cargo test -q -p marklore-core --test i18n_check` (`scripts/i18n-check.sh`) |
| Non-zero tests run (and self-test) | `scripts/cargo-test-nonzero.sh` (`scripts/cargo-test-nonzero-selftest.sh`) |
| Versioning, reentrancy, identity, write path, feature size | review only |

Allowed disk-write channels in `marklore-gate` are the `#[allow(clippy::disallowed_methods, reason = "…")]` attributes on `mod` declarations (plus the log writer in `main.rs`).

## Exceptions

- None beyond the baseline. A new exception is named here with the date and the task that removes it, and needs a maintainer's OK.

## Lessons (L1–L15)

Design lessons from moving Marklore off Electron, numbered as code comments cite them (`ARCHITECTURE.md L2`). Each names what enforces it; a lesson without a test is not done.

| # | Lesson | Enforced by |
|---|---|---|
| L1 | Never edit Markdown through source offsets mapped from the screen. Marklore's 2026-10-20 "direct editing" did that and broke on formulas + list Enter + ordered lists + IME. | `marklore-core` edits a typed block/inline tree (`model.rs`); there is no API that applies a keystroke to source text. |
| L2 | Untouched top-level blocks are written back byte for byte; an edited block is merged onto its own source (Myers alignment of "as read" vs "as now", both written from the tree) and verified by re-parsing; if verification fails the block is written from the tree; a note that does not round-trip on open is opened read-only. Same contract as the Electron version's `src/rich/markdown.js` (`load`/`write`/`merge`). | `core::doc::Document::{open, save}` and `core::merge`; tests `roundtrip_*` (open → save is identical for every fixture) and `edit_*` (an edit changes bytes only inside the edited block). |
| L3 | Do not borrow Quiet.md's `preserve()`: in testing it escaped HTML (`<a id>` → `\<a id>`), turned `$$…$$` into inline `$…$`, rewrote table separators and list indents, and doubled backslashes after an edit (`$\alpha$` → `$\\alpha$`). | Fixture `fixtures/quiet-traps.md` holds exactly these constructs; tests assert them byte-identical after open/save and after editing a neighbouring block, and assert an edited formula keeps single backslashes. |
| L4 | Formulas use RaTeX (it matched KaTeX on all 11,496 formulas of a real note collection, widths within 1% for 96% of uses), not katex-rs or a CSS emulation. Keep Marklore's normalisation (`align`/`equation`/`gather` → `aligned`) and KaTeX's 1.21em scale. `\tag` goes to the right margin as KaTeX does. | `marklore-math`: `layout(tex, display) -> Formula`; tests for normalisation and tag placement. |
| L5 | Draw formula glyphs through GPUI's text system with the KaTeX fonts (crisp at every scale, no bitmaps). Quiet.md needed a GPUI patch to load KaTeX fonts that lack an `m` glyph (its patch 0002); expect it. | The window paints `DisplayList` glyphs with `paint_glyph`, rules with `paint_quad`; a scale sweep screenshot at 100/150/200%. Fallback only if fonts fail to load: SVG via `paint_svg`. |
| L6 | An inline formula is one unit: the first Backspace beside it selects it, the second deletes it; arrows step into it and open its source; leaving closes it. **While an IME composition is active, a formula never opens or closes.** | `core::edit` commands + tests; the input handler checks `marked_range` before toggling. |
| L7 | Parse with `pulldown-cmark` 0.13 using byte offsets only to split top-level blocks and read inline structure; add Marklore's own rules: `$…$`/`$$…$$` delimiters as Marklore reads them, `|` inside math in table cells, `$5`-style money not read as math, CJK-friendly emphasis, raw HTML kept verbatim. | `core::parse`; tests ported from `tests/vectors` and `tests/rich-markdown.test.mjs` of the Electron version where they apply. |
| L8 | No WebView anywhere (memory, cross-platform drift). | No `webview` feature in any dependency; `cargo tree` check in CI. |
| L9 | Build on **gpui-fast** (retained mode, less CPU and power). gpui-fast caches views: every state change goes through `entity.update`/`cx.notify()`, never interior mutability. | `crates/marklore-gate/Cargo.toml` depends directly on vendored `gpui-fast`; idle CPU, typing latency and scroll are measured on the heaviest test note. |
| L10 | Windows builds are cross-compiled on Linux with `cargo-xwin`. GPUI's Windows renderer precompiles shaders with `fxc.exe` only when building **on** Windows in release; upstream compiles them at run time only with debug assertions, and then unoptimised (`D3DCOMPILE_SKIP_OPTIMIZATION`). The vendored renderer compiles them at run time, optimised, whenever fxc cannot (`gpui_runtime_shaders`), so the test profile runs without debug assertions. | `[profile.gate]` in `Cargo.toml`; `vendor/PATCHES.md`. |
| L11 | Linux build host (6 cores, 15 GB): use huacnlee/cargo (one shared, size-capped build directory); not blaze (no Windows, no build output, 6–10 GB RAM) and not relax (experimental, Windows untested). Jobs capped at 4; test builds without LTO, line tables only. | `.cargo/config.toml`, `Cargo.toml` profiles. |
| L12 | Keep logic out of the GUI crate so most work is tested headless in seconds. | Crates: `marklore-core` (no GUI deps), `marklore-math`, `marklore-gate` (thin GPUI shell). |
| L13 | Users' notes never leave their machine. Round-trip checks on real notes run locally as a command-line tool, read-only; only counts are reported. | `marklore-core` binary `roundtrip-check`. Committed fixtures are synthetic or come from the Electron version's public test fixtures. |
| L14 | Tests and tools never take the foreground or touch the user's real profile. | Automated checks use a scratch data folder (`MARKLORE_DATA_DIR`) and never activate their windows. |
| L15 | Long notes are virtualised: only blocks near the viewport are laid out and painted. Lessons carried over: the block holding the caret is never skipped (Electron 2026-11-06: a skipped block misplaced the caret); heights not yet measured are estimated and corrected without moving what the reader looks at (virtua/TanStack Virtual's measured heights and scroll anchoring); formulas are laid out only near the viewport and cached per block (RaTeX ~65 µs each; heavy notes have thousands); a font arriving re-measures only blocks that use it (Electron v0.6.6 fix); images decode at display size and release their pixels off screen (Quiet.md patch 0013). | Blocks live in GPUI's variable-height `list` (`ListState`); core gives a height estimate per block (characters, lines, formula count, in the spirit of Pretext); tests: scrolling to the middle and end of a synthetic 4,000-formula note keeps the top block steady when heights above change; the active block stays laid out. |

Reference code read while porting (not copied blindly): `longbridge/nsh` (`crates/nsh-base/src/rich_editor/`, `text_view/math.rs`), `s1dashu/quiet-md` (`src/editor/text.rs`, `vendor/PATCHES.md` 0002; not its `preserve()`, L3), the Electron version (`src/rich/markdown.js`, `src/rich/math.js`, `src/rich/commands.js`, `src/offscreen-blocks.js`, `src/formula-hydration.js`), GPUI `list`/`ListState` (Zed), `longbridge/gpui-fast`, `inokawa/virtua`, `TanStack/virtual`, `chenglou/pretext` and `egoist/mygo`.
