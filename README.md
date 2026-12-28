<div align="center">

![Marklore app logo](docs/media/logo.svg)

# Marklore

English · [简体中文](README.zh-CN.md)

**A Markdown knowledge base built for long reading, written together with AI.**

<!-- TAGLINE OPTIONS:
1. A Markdown knowledge base built for long reading, written together with AI.
2. Read deeply, mark on the page, and co-write with AI — all on plain Markdown files.
3. A native Markdown reader and notebook where AI drafts become lasting knowledge.
-->

[![Release](https://img.shields.io/github/v/release/eigenfold/marklore?include_prereleases&label=release)](https://github.com/eigenfold/marklore/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-285e50)](LICENSE)

[![Awesome GPUI: listed](docs/media/awesome-gpui.svg)](https://zed-industries.github.io/awesome-gpui/?q=Marklore)

<a href="https://github.com/eigenfold/marklore/releases/latest"><img src="docs/media/download-windows.svg" height="56" alt="Download Marklore for Windows"></a>
<a href="https://github.com/eigenfold/marklore/releases/latest"><img src="docs/media/download-macos.svg" height="56" alt="Download Marklore for macOS"></a>

<sub><a href="https://github.com/eigenfold/marklore/releases/latest">Release notes and checksums</a> · <a href="https://github.com/eigenfold/marklore/releases">All versions</a> · <a href="#install-and-quick-start">How to install</a></sub>

[Writing Notes with AI](#writing-notes-with-ai) · [Five Pillars](#five-pillars) · [How Marklore Compares](#how-marklore-compares) · [Install & Quick Start](#install-and-quick-start) · [User Guide](docs/user-guide.md)

</div>

![Marklore full-window reading view — library tree on the left, typeset equations, tables, and section fold rails in the centre, and live outline with backlink badges on the right](docs/media/main-window-en.png)

## Writing Notes with AI

More and more notes are no longer typed by hand alone but written together with AI, so you and AI need one workflow in which each can take the other's output as input, round after round. Turning a rough draft into notes you trust takes two things: a smooth revision loop — AI drafts, you read and mark, AI proposes changes, you review each one, and the next round begins — and a web of linked notes you can read, look up, write, review, and organize in one window. Marklore is designed around both.

### Loop in time: how a note gets revised

1. **AI writes a draft** into your folder — directly as `.md` files, or as a new-note proposal.
2. **You read it on a typeset page** tuned for long sessions: paired Latin/CJK fonts, equations, sortable tables, diagrams, and foldable sections.
3. **Select and mark as you read**: highlight a passage and press `Ctrl+Alt+M` to leave an instruction for AI, across as many places and notes as you like.
4. **AI reads your marks and selection over MCP**: Marklore's built-in local MCP server (`Settings → AI assistant` connects Claude Code, Codex, or any MCP client) exposes only the libraries you allow, along with your marks, open note, and current selection, and receives edit proposals back.
5. **Accept or reject each change in place**: review insertions and deletions directly on the rendered page or in a source diff, decide change by change, and attach a short reason when rejecting.
6. **Written back as plain Markdown**: accepted edits save in one step; AI sees your decisions and reasons and carries on with the next round.

- **No copy-paste** between chat terminals and note files.
- **AI never overwrites a file without your consent**: over MCP, edits stay as proposals until you accept them; if an external tool edits a note on disk while you have unsaved changes, Marklore stops at a conflict bar instead of overwriting your draft.
- **Plain `.md` from start to finish**: marks and pending proposals live in your local user profile rather than polluting the Markdown source, so any editor, Git workflow, or other AI tool can continue immediately.

![Human–AI revision loop — select text on the typeset page to add a mark, review AI edit proposals in place, accept or reject changes with a reason, and save back to plain Markdown](docs/media/ai-review-en.gif)

### Loop in space: read, look up, write, and revise in one window

- **Look up while reading**: hover any local link to preview the target section, theorem, or equation in a floating card, and click **Pin preview** to keep it beside your page as a movable, resizable floating reference window. Backlink badges beside headings and anchored paragraphs show which notes cite them, from which section, and in which sentence; equation references jump smoothly and `Alt+←` returns to your exact spot.
- **Link without typing paths**: right-click any heading, definition, formula, or paragraph and choose **Copy link to here** (generating an `<a id="…"></a>` anchor automatically when needed). Pasting that link into another note converts it to a clean relative path; pressing `Ctrl+K` searches notes, headings, and anchors as you type.
- **Find without leaving**: library search (`Ctrl+Shift+F`) searches file names and full text as you type (including single CJK characters), lands directly on the matching sentence—or previews it via `Space`—and keeps the result list open for the next match.
- **Reorganize without breaking links**: renaming or moving a note lists every affected link across the library, rewrites them on confirmation (patching open unsaved drafts in memory without forcing a save), and restores everything with a single undo. Folder index pages (`_目录.md` / `SUMMARY.md`) and the file tree maintain multi-level page hierarchies.
- **Give AI context without describing it**: connected AI assistants automatically know which note is open and which passage is selected, and your marks can span multiple notes in one batch.
- **Take it out in one step**: export a single note or merge a folder, subpage tree, or tab group into standalone offline HTML or bookmarked PDF (or an HTML folder / `.zip`), preserving `#` section folds and `<details>` folds, the outline, and cross-note links. PDF export uses an installed Google Chrome or Microsoft Edge.
- **The data layer closes too**: plain `.md` files plus standard `#heading` and `<a id="…"></a>` anchors mean any editor, Git repository, or AI agent sees the exact same knowledge web—with zero lock-in files inside your folders.

![Closed-loop overview — left: five-step time loop from AI draft and marking to in-place proposal review and plain Markdown; right: single-window space loop combining library search, backlinks popover, pinned floating preview, and AI marks and proposals](docs/media/overview-pair-en.png)

## Five Pillars

Each pillar exists to make one step of that closed loop effortless over hours of daily work.

### 1. Comfortable to read

Long technical and bilingual notes read like a book rather than a raw editor buffer:

- **Paired Latin and CJK typography**: built-in and on-demand SHA-256-verified font pairings—including Source Serif 4 or Literata paired with Source Han Serif (Noto Serif SC), LXGW WenKai, Noto Sans SC, and Maple Mono CN—align Latin lowercase x-height to CJK characters, add automatic `+100` weight compensation to Song serif CJK runs so fine horizontal strokes match Latin density, and tune weights across light/dark themes and display DPI.
- **Curtain-style `#` section folding with guide rails**: headings fold and unfold level by level in Read mode (`Alt+Shift+[` / `]`) with left-margin guide rails that bend cleanly into thematic breaks (`---`) and nest naturally with `<details>` fold blocks.
- **Select-to-mark while reading**: add AI marks (`Ctrl+Alt+M`) straight from Read mode without editing utensils in the way, or optionally enable the selection format bar in Read mode for one-click highlights and text colors saved as standard inline HTML.

![Serif reading view — Source Serif 4 typography, curtain-style section fold guide rails, a horizontal rule and a details block, and selecting a passage to mark while reading](docs/media/reading-typography-en.png)

### 2. Read like a browser

Navigate a multi-hundred-note library without losing your train of thought:

- **High-density tabs and tab groups**: tabs shrink gracefully to fit twenty-plus open notes with hover content previews and collapsible colored tab groups.
- **Position-preserving history**: `Alt+←` / `Alt+→` and mouse side buttons step back and forth across notes, outline jumps, and equation links while restoring your exact scroll offset.
- **Hover peek, pinned floating preview, backlinks, and merged export**: preview any link, search hit, or backlink in place, pin it into a floating window for side-by-side comparison, inspect sentence-level citations at the target, and merge related notes into a single navigable HTML e-book or PDF.

![Browser-like reading workflow — colored tab groups at top, hovering a link and pinning it into a floating preview window, inspecting backlink citations, and stepping back with Alt+Left](docs/media/browser-reading-en.gif)

### 3. Rigorous like LaTeX

Write and cross-reference math-heavy notes without leaving plain Markdown:

- **Native RaTeX math layout**: typesets `$…$`, `$$…$$`, `\(…\)`, `\[…\]`, and multi-line environments (`align`, `equation`, `gather`, `multline`) using KaTeX fonts drawn directly through the system's text engine (DirectWrite on Windows)—crisp at every display scale, optically scaled to serif or sans body text, and keeping vertical bars (`$|x|$`, `$\|f\|_2$`) intact inside Markdown table cells.
- **Equation-level `\tag` and clickable references**: display equations with `\tag{1}` (or `\tag*{…}`) keep the formula centered and baseline-align the tag at the right margin. Pair an equation with `<a id="eq-…"></a>` (or right-click any display formula and choose **Copy link to here**), and every reference such as `[equation (1)](#eq-ft)` or `[Parseval's identity](Fourier%20Analysis.md#eq-parseval)` becomes clickable, hover-previewed, counted in backlinks, and shown as rendered math symbols in the outline.

![Rigorous equation numbering and references — right-aligned equation tags, rendered math anchors in the outline, hover formula preview card, and smooth anchor jump](docs/media/equation-references-en.gif)

### 4. WYSIWYG in place

Edit the page in the exact layout you read it in, without noisy source shifts or dirty Git diffs:

- **Markup stays out of the way**: edit formulas (in a floating TeX popover by default so the paragraph never reflows), table cells, links, images (drag to resize, align, or arrange in side-by-side columns), YAML front-matter properties, and `<details>` fold blocks right where they stand.
- **Zero-jump mode switching**: moving between Read (`Ctrl+1`) and Edit (`Ctrl+2`) keeps your exact scroll position; double-clicking any word in Read mode enters Edit mode with that word selected, and an optional synchronized Source split pane (`Settings → Edit → Show the source pane in Edit mode`) is available whenever you want raw Markdown beside the page.
- **Byte-preserving save**: saving (`Ctrl+S`) merges edits only inside the blocks you touched and writes every untouched block back byte for byte—no reformatted tables, no escaped characters, and minimal diffs for Git and AI tools.

![In-place WYSIWYG editing — editing a formula in the floating TeX popover without paragraph reflow, editing a table cell and resizing a side-by-side image in place, and saving with byte-preserved Markdown source](docs/media/wysiwyg-editing-en.gif)

### 5. Native: fast, smooth, light

Marklore `0.7` is written in Rust on [`gpui-fast`](https://github.com/longbridge/gpui-fast), [Longbridge](https://github.com/longbridge)'s high-performance GPUI branch, with Windows-specific improvements to DirectWrite text shaping and kerning, IMM32 input-method (IME) composition across editors and pickers, Direct3D 11 frame latency and texture-atlas pooling, and flash-free dark-mode window creation.

| Metric | Native Marklore (`0.7.0-preview.1`) |
| --- | --- |
| **Warm startup** (first frame presented) | **~150 ms** |
| **Typing & scrolling** | Only visible blocks are laid out. In a 950,000-character note, a key press reaches the updated frame in 1.2 ms median (95% within 1.8 ms); each wheel step takes 1.6 ms of frame work median (95% within 3.7 ms) |
| **High-refresh pacing** | Vsync-paced smooth scrolling; the frame work above stays well under the 8.3 ms budget of a 120 Hz display |
| **Memory footprint** | One native process, no bundled browser. About 130 MB with a 950,000-character note open (about 90 MB working set after 10 idle minutes); about 220 MB with a 1,000-note library and 24 tabs open; close to 0% CPU when idle |

> Measured on an Intel Core i5-1135G7 laptop (Iris Xe graphics), Windows 10, with a `0.7.0-preview.1` test build in a 1000×780 window, using `scripts/perf-bench.ps1` and `scripts/perf-stress.ps1` from this repository.

## How Marklore Compares

Single-file WYSIWYG editors such as Typora excel at clean, distraction-free writing in one document at a time; vault-based tools such as Obsidian offer a deep plugin ecosystem and custom workspace views. Marklore focuses on a different intersection: **long-form technical reading and structured human–AI co-writing directly on an untouched folder of plain `.md` files**.

| Capability | Marklore | Single-file WYSIWYG editors (e.g. Typora) | Vault & plugin knowledge bases (e.g. Obsidian) |
| --- | --- | --- | --- |
| **Plain files on disk** | Plain `.md` folder; zero hidden config folders written inside your library | Plain `.md` files | Plain `.md` files with a `.obsidian/` vault config folder |
| **Byte-preserving save** | Untouched blocks stay byte-for-byte identical on save | Re-serializes edited documents according to editor formatting rules | Preserves raw source text via live source/preview editor |
| **AI proposals & in-place review** | Built-in local MCP server; per-change rendered & source diff review with rejection reasons | External tools edit files directly | Via community plugins |
| **AI marks & page annotations** | Cross-note instructions for AI (`Ctrl+Alt+M`) plus page highlights/colors in plain HTML | Manual inline HTML / highlights | Via plugins or callout/comment syntax |
| **Backlinks & pinned previews** | Built-in section- and sentence-level backlink badges, hover peek, and pinned floating preview windows | Single-document focus (no cross-note backlink index) | Built-in backlinks and hover page previews |
| **Equation `\tag` & references** | Native RaTeX `\tag{…}` + `<a id>` anchors with clickable jumps, hover preview, and math outline entries | MathJax / KaTeX rendering and equation numbering options | MathJax rendering; cross-note equation previews via anchors/blocks or plugins |
| **Local, no account or telemetry** | 100% local and offline; network used only when you check for updates or download optional reading fonts | Local files; license activation | Local files; optional paid sync/account services, no telemetry by default |
| **Native performance** | Rust + `gpui-fast` (single native binary, ~150 ms warm startup) | Hybrid webview / Electron architecture depending on platform | Electron / Chromium runtime |

## Install and Quick Start

### Windows 10 / 11 (x64)

Download from the [latest release](https://github.com/eigenfold/marklore/releases/latest) (no administrator rights required):

- **Installer** (`Marklore-Setup-v…-x64.exe`): installs per-user (`%LOCALAPPDATA%\Programs\Marklore Preview`) with Start menu and `Settings → Apps` entries, side by side with Marklore 0.6.8.
- **Portable zip** (`Marklore-v…-win-x64-portable.zip`): extract anywhere and run `Marklore.exe` (create a `data` folder beside `Marklore.exe` or toggle `Settings → System & updates → Portable mode` to keep all data next to the executable).

Builds are not code-signed yet: if Windows SmartScreen prompts on first launch, choose **More info → Run anyway** (checksums are in the `SHA256SUMS` file of the same release).

> **Upgrading from Marklore 0.6.8 (Electron)?** Installing and first launching the native preview moves an existing Electron profile to `%APPDATA%\Marklore-Electron`, where 0.6.8 does not look by default. See the [0.7.0-preview.1 Release Notes](docs/release-notes-0.7.0-preview.1.md) for running 0.6.8 alongside or rolling back.

### macOS

The [latest release](https://github.com/eigenfold/marklore/releases/latest) includes a native macOS `.dmg` (`Marklore-v…-macos-arm64.dmg`) for **Apple Silicon (M1 or later)** on **macOS 13 or newer** (early preview: built and started on GitHub's Macs, with little use by hand yet). Because the build has no Apple signature yet, **macOS blocks the first launch**:

1. Open the `.dmg`, drag **Marklore.app** to **Applications**, and try opening it once.
2. Open **System Settings → Privacy & Security**, scroll down to the Security section, and click **Open Anyway**.

There is no build for **Intel Macs** at present.

### Quick Start

Open a Markdown file (`Ctrl+O`), add a knowledge-base folder (`Ctrl+Shift+O`), or open the built-in interactive tour via `Settings → System & updates → Open sample library`.

| Mode / Action | Shortcut |
| --- | --- |
| **Read / Edit / Source mode** | `Ctrl+1` / `Ctrl+2` / `Ctrl+3` |
| **Save / New note / Start page** | `Ctrl+S` / `Ctrl+N` / `Ctrl+T` |
| **Search all notes / Peek at match** | `Ctrl+Shift+F` / `Space` |
| **Find & replace in current note** | `Ctrl+F` / `Ctrl+H` |
| **Back / Forward (keeps scroll spot)** | `Alt+←` / `Alt+→` (or mouse side buttons) |
| **Mark selection for AI** | `Ctrl+Alt+M` |

Full details on portable mode, in-app updates, recommended `AGENTS.md` library conventions for AI assistants, folder index pages (`_目录.md` / `SUMMARY.md`), link refactoring, batch export, and all keyboard shortcuts live in the **[User Guide](docs/user-guide.md)** ([简体中文](docs/user-guide.zh-CN.md)).

## License

Marklore's own code and documentation are released under the [MIT License](LICENSE). Third-party crates, vendored components (`gpui-fast`, `ondine-compiler`), and bundled/downloadable fonts remain under their respective licenses as listed in `THIRD-PARTY-NOTICES.txt`.
