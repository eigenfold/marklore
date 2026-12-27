# Marklore User Guide

English · [简体中文](user-guide.zh-CN.md) · [Back to README](../README.md) · [0.7.0-preview.4 Release Notes](release-notes-0.7.0-preview.4.md)

This guide covers daily reading, editing, library organization, AI collaboration, export, installation, and troubleshooting in Marklore (`0.7.0-preview.4` native desktop edition).

---

## 1. Installation, Portable Mode, and Updates

### Windows 10 / 11 (x64)

Download from [GitHub Releases](https://github.com/eigenfold/marklore/releases). Neither option requires administrator rights, and the native executable is statically linked against the Windows CRT (no separate Visual C++ Redistributable is needed):

- **Installer** (`Marklore-Setup-vX.Y.Z-x64.exe`): installs per-user by default into `%LOCALAPPDATA%\Programs\Marklore` (you can choose another folder, such as on `D:`), creates a Start menu shortcut, and adds an uninstall entry under Windows `Settings → Apps`. It removes older versions of Marklore (0.6.8 and the previews, also from another folder) and keeps your notes and settings. If you had chosen another folder for the older version, setup offers it again.
- **Portable archive** (`Marklore-vX.Y.Z-win-x64-portable.zip`): extract anywhere and launch `Marklore.exe`. Unlike the earlier Electron zip, `Marklore.exe` is a single self-contained native binary bundled alongside `LICENSE`, `THIRD-PARTY-NOTICES.txt`, and `README.txt`.

Because preview releases are not code-signed, Windows SmartScreen may show an unknown-publisher warning on first launch: choose **More info → Run anyway**. To verify a download against `SHA256SUMS-vX.Y.Z.txt`:

```powershell
Get-FileHash .\Marklore-Setup-v0.7.0-preview.4-x64.exe -Algorithm SHA256
```

Want an interactive tour first? Open `Settings → System & updates → Open sample library` at any time to browse sample notes with equations, sortable tables, diagrams, backlinks, and AI review demos.

### Profile Migration from Marklore 0.6.8 (Electron)

Unless overridden by `MARKLORE_DATA_DIR`, a portable `data` folder beside `Marklore.exe` (on non-installed copies), or existing `marklore.data` / `marklore-gate.*` files inside the program folder, native Marklore stores its user profile in `%APPDATA%\Marklore` (marked by `marklore.data`, and reused directly on later runs). (If `%APPDATA%\Marklore` holds unrelated files from another app, an installed copy stops whereas a non-installed copy uses the program folder for that session.)

- **First launch over an Electron profile**: when `%APPDATA%\Marklore` lacks `marklore.data` and contains Electron profile entries (and `%APPDATA%\Marklore-Electron` does not yet exist), first launch renames `%APPDATA%\Marklore` to `%APPDATA%\Marklore-Electron`—where Marklore 0.6.8 (Electron) does not look by default—and creates a fresh native profile in `%APPDATA%\Marklore` containing `marklore.data`. Quit Marklore 0.6.8 completely (including the system tray icon) before first launch; if both an Electron `%APPDATA%\Marklore` and `%APPDATA%\Marklore-Electron` already exist, startup stops without modifying either folder.
- **Keeping 0.6.8 alongside (or going back)**: setup removes an installed 0.6.8, so use its portable `.zip`: either launch it with `FOLIO_DATA_DIR=%APPDATA%\Marklore-Electron` scoped to that 0.6.8 process while the new version uses `%APPDATA%\Marklore` (do not set `FOLIO_DATA_DIR` user-wide without `MARKLORE_DATA_DIR`), **or** isolate the new version using its portable `.zip` with a `data` folder beside `Marklore.exe` (or `MARKLORE_DATA_DIR=%APPDATA%\Marklore-Preview`, without running an installed copy without `MARKLORE_DATA_DIR`), **remove or rename the native `%APPDATA%\Marklore` folder first** (so `marklore.data` is removed), and **copy `%APPDATA%\Marklore-Electron` back to `%APPDATA%\Marklore`** for 0.6.8. To roll back permanently to 0.6.8, quit and uninstall Marklore, install 0.6.8 again, remove or rename native `%APPDATA%\Marklore`, and move or copy `%APPDATA%\Marklore-Electron` back to `%APPDATA%\Marklore`; full steps are in the [0.7.0-preview.1 Release Notes](release-notes-0.7.0-preview.1.md).

### Portable Mode

For the portable `.zip` build, turn on `Settings → System & updates → Portable mode` (or create a `data` folder next to `Marklore.exe` before first launch) to store tabs, recovery drafts, recent files, AI marks, downloaded fonts, backups, and settings in `data` beside the executable—ideal for a USB drive.

- Enabling Portable Mode saves your current state, copies your profile into `data`, and switches over; turning it off copies the data back to `%APPDATA%\Marklore`, writes `data\DISABLED`, and renames `data` to `data-disabled` on the next launch rather than deleting your files.
- Installed copies (`Marklore-Setup-vX.Y.Z-x64.exe`) disable Portable Mode so in-place upgrades and uninstallation never wipe user data inside the program directory.
- For isolated testing, set the environment variable `MARKLORE_DATA_DIR` to an absolute directory path before launching (never share one data directory across two simultaneously running instances).

### macOS

`0.7.0-preview.4` includes a native macOS build (`Marklore-v0.7.0-preview.4-macos-arm64.dmg`) for **Apple Silicon (M1 or later)** on **macOS 13 or newer** (early preview: built and started on GitHub's Macs, with little use by hand yet). Because it has no Apple signature, macOS refuses the first launch:

1. Open `Marklore-v0.7.0-preview.4-macos-arm64.dmg`, drag **Marklore.app** to **Applications**, and try opening it once.
2. Open **System Settings → Privacy & Security**, scroll down to the Security section, and click **Open Anyway**.
3. To verify the download against `SHA256SUMS-v0.7.0-preview.4.txt`, run `shasum -a 256 Marklore-v0.7.0-preview.4-macos-arm64.dmg`.

User data is stored in `~/Library/Application Support/Marklore` unless overridden by `MARKLORE_DATA_DIR`. Intel Macs are not included in this native build and can continue using the experimental unsigned `.dmg` builds on the **`0.6.x` (Electron) release line**.

### Updates, System Integration, and Uninstalling

- **In-app updates**: open `Settings → System & updates → Version` and click **Check for updates**. On Windows, when a newer release is available, click **Update now**: Marklore downloads it, verifies its SHA-256 digest against the release `SHA256SUMS`, saves open tabs and drafts, replaces the binary in place, and restarts—keeping your shortcuts, file associations, and sign-in startup registration intact. If the program folder is not writable, Marklore opens the release page instead. On macOS, **Check for updates** checks for newer `.dmg` releases and opens the release page to download instead of replacing the app in place. (`Check for updates at startup` is off by default; apart from update checks and optional font downloads that you initiate, Marklore makes no network requests.)
- **Tabs at startup**: `Settings → System & updates → Restore tabs at startup` decides when your last tabs come back: `Not when opening a file` (default: a window started by opening a file shows only that file, does not keep its tabs, and quits when you close it instead of staying in the tray; its top bar says **Temporary window**, and clicking that label or starting Marklore normally keeps the window and brings your last tabs back), `Always` or `Never`. Unsaved drafts always come back.
- **Tray, Dock, and file associations**: on Windows, `Stay in the tray when the window closes` and `Start in the tray at sign-in` under `Settings → System & updates` are off by default, and registering Markdown files adds Marklore to your user account's **Open with** candidates without hijacking your default app or requiring admin rights (click **Default app…** to make Marklore the default `.md` handler). On macOS, those Windows-only settings are hidden; closing the window keeps Marklore in the Dock until **Quit** (`⌘Q`), and Finder file association comes from **Marklore.app**.
- **Uninstalling**: on Windows, uninstall the setup build via Windows `Settings → Apps` (or `Uninstall Marklore.exe` in its install folder), which also removes sign-in startup and file registrations pointing to it; for the portable zip, delete its folder. On macOS, move **Marklore.app** to the **Trash**. User data in `%APPDATA%\Marklore` (and any preserved `%APPDATA%\Marklore-Electron`) on Windows or `~/Library/Application Support/Marklore` on macOS is left intact; remove it manually if you want to erase local drafts and backups.

---

## 2. Opening Notes, Library Search, and the File Tree

### Opening Files and Library Folders

Use **Open file** (`Ctrl+O`) to open individual Markdown files, **Open folder** (`Ctrl+Shift+O`) to add a folder to your library, or drag `.md` files straight into the window. Opening an already-open note switches to its existing tab without overwriting unsaved edits. Other notes open in a new tab, or in the current one if you choose so (see [Tabs](#tabs-section-folding-and-smooth-scrolling)). `Ctrl+N` creates a new note; `+` or `Ctrl+T` opens the **Start** tab (keyboard-navigable recent files and folded library overview).

### Library Search (`Ctrl+Shift+F`)

Type in the search box above the library (`Ctrl+Shift+F`; if a short phrase is selected in the note, pressing `Ctrl+Shift+F` pre-fills it):

- **Instant full-text and file-name matching**: searches up to 5,000 notes (and 20,000 folders, indexing notes up to 2 MB each) across opened library folders as you type, case-insensitively. Single Chinese or Japanese characters match directly without word segmentation; space-separated words must all appear in the note, and `"quoted phrases"` match exact sequences.
- **Ranked context snippets**: title and file-name hits rank first, followed by heading hits and match frequency (up to 50 notes shown, 3 matching sections and sentences shown initially per note and expandable up to 50, with inline formulas typeset).
- **Jump or peek without losing the list**: click a result (or press `Down` / `Up` and `Enter`) to open the note right at the highlighted sentence while keeping the result list open for the next hit. Press `Space` or `Ctrl+P` (or hover with `Ctrl` held) to inspect the match in a live peek card beside the list, and click **Pin preview** to keep it floating on screen.
- **Large and remote folders**: search works immediately on notes already indexed while a large folder (such as an SSHFS-Win or rclone drive) finishes scanning. Tool directories (`node_modules`, Python/conda environments, `site-packages`, `__pycache__`, `.git`) are skipped automatically. Right-click any data or output folder in the tree and choose **Leave out of search & backlinks** to exclude it (restore anytime in `Settings → Navigation & files → Folders left out of search`).

### Managing Notes in the File Tree

Drag the sidebar border to resize it (double-click to reset; keyboard `Left` / `Right` adjusts by 16 px, `Shift+Left` / `Right` by 48 px). Navigate the tree purely from the keyboard (`Down` from an empty search box, arrow keys to move/expand/collapse, `Enter` to open, `F2` to rename, `Delete` to move to the Recycle Bin, `Shift+F10` for the context menu).

- **Focus a subfolder**: right-click any folder and choose **Focus this folder** (`Ctrl+Shift+.`) to scope the tree view to that subtree; press `Esc` or `Alt+←` in the tree to return to the full library.
- **One name per note**: a note's display name is its leading level-1 heading (`# Title` right after any YAML front matter), falling back to its file name. Characters illegal in Windows file names (`\ / : * ? " < > |`) map cleanly to full-width equivalents when creating or renaming files. Editing a note's leading `#` heading and saving (`Ctrl+S`), or pressing `F2` in the tree, updates the file name, leading `#` heading, front-matter `title` (if present), folder index entry, and incoming links across the library together. Right-click a note or folder and choose **Unify names…** to preview and align mismatched file names, headings, and index titles in one undoable batch.

### Renaming, Moving, and Repairing Links

- **Move and link rewriting**: drag a note onto a folder or choose **Move to…** (type to filter folders). Whenever a rename or move affects links in other notes, Marklore lists every affected note and link count first. Confirming rewrites relative links, `#heading` anchors, and `assets/` paths while preserving link text, angle-bracket syntax, and URL encoding—and patches open unsaved tabs directly in their in-memory drafts without forcing a disk write. Every touched file is backed up first, and **Undo** in the toast (or **Undo last rename or move** in the tree context menu) restores all files and drafts in one step.
- **Repairing external broken links**: if an external script, Git operation, or file manager renames or deletes a file outside Marklore, Marklore never guesses silently—broken links appear with a red dashed underline (and missing entries in folder index files show a red badge). Right-click a broken link in Read mode and choose **Repair link…** to pick from recently moved/renamed files or same-name candidates, remove the link, or create the missing note.

### Folder Index Pages (`_目录.md` and `SUMMARY.md`)

By default, folders sort subfolders before notes alphabetically. If a folder contains `_目录.md` (compatible with OneNote exports) or `SUMMARY.md`—an ordinary Markdown list of relative links with indentation for subpages—both the file tree and the index page's rich directory view follow its custom order and hierarchy:

- Reorder or nest pages by dragging in the tree (or in Edit mode inside the index page itself), or with `Alt+Up` / `Alt+Down` and `Alt+Shift+Right` / `Alt+Shift+Left`. Only the affected list lines change; all other formatting stays. Marklore asks before creating `_目录.md` in a folder that does not have one yet.
- Hover a folder row (or the library root) and click **Open contents** to browse a multi-level table of contents with one-line note excerpts (`Settings → Navigation & files → Folder index excerpts` can show excerpts inline or on hover) and `Alt+Shift+]` / `Alt+Shift+[` level-by-level expansion.

---

## 3. Working with AI Assistants

Marklore supports two complementary ways to co-write with AI on plain `.md` files.

### Direct Folder Co-Editing and Conflict Protection

Point Claude Code, Codex, or any file-editing agent at your library folder:

- New `.md` files appear automatically in the library tree, and saved open notes re-render as soon as changes land on disk.
- If a note has unsaved edits in Marklore when an external tool modifies the file on disk, Marklore never overwrites your work: a conflict bar appears at the top offering **Load disk version**, **Save my copy as…**, or **Keep editing**.

### Proposals and Marks over Built-In MCP

To keep AI read-scoped and review every edit before it touches a file, connect your assistant to Marklore's built-in local MCP server (no cloud relay, no extra background daemon to install):

1. **Grant library access**: open `Settings → AI assistant` and toggle on the folders under **Libraries AI may read**. Disabled libraries, folders excluded from search, and hidden directories remain invisible to AI. The AI can also look at the pictures in its notes (PNG, JPEG, GIF and WebP) when their files lie in the libraries opened to it; a picture outside them stays closed to AI even when Marklore shows it in the window.
2. **Connect in one click**: click **Connect** beside Claude Code or Codex to write Marklore's MCP entry into its config (restart any already-running terminal session so it picks up the server), or click **Copy setup** to copy JSON for any other MCP client.
3. **Leave marks while reading (`Ctrl+Alt+M`)**: select text in any saved note, press `Ctrl+Alt+M` (or right-click → **Mark for AI…**), type your instruction, and press `Ctrl+Enter`. Marked passages show an ochre underline and can span multiple notes. If a marked passage is reworded or removed later, the panel and the mark's card say it is no longer in the note and keep the original quote. Open the toolbar **Marks** panel to click **Check the Marklore marks** (copying that prompt for your active AI chat)—or click **Hand to a background AI** to let a background Claude Code run process the marks into proposals while you continue reading. The AI reads the saved files, so if a note with open marks has unsaved changes, Marklore asks you to save it first. Connected assistants also see which note is currently open and what text is selected, so prompts like *"tighten the selected paragraph"* work directly.
4. **Review proposals in place**: incoming proposals light up the star badge in the toolbar. Opening a proposal shows a review bar with two independent view toggles—**Rendered** / **Source** and **Whole note** / **Changes only**. Step through changes to click **Accept this**, **Reject this**, or **Reject this and say why…** (or **Accept all** / **Reject all**). Nothing is written to disk until the final change is decided (if the note has unsaved local edits, accepted changes merge into your draft instead of saving behind your back), AI can read your per-change decisions and rejection reasons, marks answered by the changes you accept clear automatically (after a review with mixed results, the others are open again), and `Ctrl+Z` undoes the applied proposal in one step.

Marks and pending proposals live in your local Marklore data folder, never inside your `.md` files.

### Recommended `AGENTS.md` / `CLAUDE.md` Conventions

Drop a short `AGENTS.md` (or `CLAUDE.md`) at the root of your library so any AI writing Markdown directly matches Marklore's conventions:

```markdown
# Writing conventions for this library

Notes here are plain Markdown, read and reviewed in Marklore.

- One topic per file. Start each note with a single `# Level-1 heading`, which is the note's name.
- Connect related notes with relative links, optionally targeting heading slugs or explicit anchors:
  `[Parseval's identity](Fourier%20Analysis.md#eq-parseval)`.
- Give definitions, theorems, and key equations an `<a id="…"></a>` line directly above the block
  (for example `<a id="thm-erm"></a>` above `**Theorem (ERM).**`, or `<a id="eq-ft"></a>` above `$$`),
  and number referenced display equations with `\tag{1}`.
- Put inline math in `$...$`; put display math between `$$` fences on lines of their own.
- Tables, fenced code blocks, and `mermaid` diagrams follow standard Markdown.
- Store note attachments in an `assets/` folder beside the note.
```

---

## 4. Reading and WYSIWYG Editing in Place

Switch at any time between **Read** (`Ctrl+1`), **Edit** (`Ctrl+2`), and **Source** (`Ctrl+3`). All three modes share one live document draft and preserve your exact scroll position when switching; double-clicking a word in Read mode jumps straight into Edit mode with that word selected. Turn on `Settings → Edit → Show the source pane in Edit mode` if you want a synchronized raw Markdown pane beside the formatted page.

### Byte-Preserving In-Place Editing

In Edit mode you type directly on the typeset page. When you press `Ctrl+S`, untouched top-level blocks are written back byte for byte, and edited blocks merge minimally onto their original source (the rare note with constructs that cannot round-trip cleanly is edited in the Source pane instead, so its bytes are never corrupted).

- **Formulas without page reflow**: clicking a formula (or pressing `Enter` on one) opens a floating TeX popover by default while the rendered equation updates live in its spot on the page (`Enter` commits inline math, `Ctrl+Enter` commits display math, `Esc` cancels as a single undo step). You can switch `Settings → Edit → Formula editing` to display-only popovers or inline source boxes if preferred.
- **Markdown input rules**: typing `**bold**`, `*italic*`, `~~strike~~`, `` `code` ``, `[text](url)`, or `$math$` formats immediately without adding backslash escapes (`Settings → Edit → Literal typing (escape symbols)` disables live formatting if you prefer explicit escapes). At line start, `# `, `- `, `1. `, `[ ] `, and `> ` create headings, lists, task items, and blockquotes; ` ```lang `, `$$`, `---`, or `<details>` followed by `Enter` creates a fenced code block, display equation, thematic break, or fold block.
- **Tables, folds, code, and links**: type directly inside table cells (`Tab` / `Shift+Tab` and arrow keys move across cells; right-click to insert/remove rows and columns or set alignment). Wrap or unwrap paragraphs in `<details>` with `Ctrl+Shift+D` (right-click to toggle **Open by default**). Click a code block's language badge to search and change its syntax-highlight language, or toggle **Wrap** and **Copy**. Edit or insert links with `Ctrl+K` (pasting a URL onto selected text turns it into a link automatically).
- **YAML properties and timestamps**: YAML front matter folds into a quiet one-line date and property count; click it to see all fields, and edit them in place in Edit mode (right-click → **Add property** switches to Edit mode for you; **Add default properties** works in either mode). Under `Settings → Edit`, configure the `{title}`, `{date}`, `{time}`, and `{datetime}` default template, optionally start new notes with properties, and optionally update existing `modified` / `updated` front-matter fields on save while preserving their original date/timezone format.
- **Format bars, Copy as Markdown, and Find & Replace**: Edit and Source modes show a non-reflowing top format toolbar, plus a floating selection bar (also available in Read mode via `Settings → Reading & typography → Selection format bar in Read mode`, with remembered highlight and text colors saved as standard inline HTML). `Ctrl+C` in Read/Edit copies clean Markdown source (preserving `$…$` math and link targets); `Ctrl+Shift+C` copies formatted HTML + plain text for rich-text apps; `Ctrl+Shift+V` pastes plain text. `Ctrl+F` (`Ctrl+H` for replace) supports match case (`Aa`), whole word, and regular expressions (`.*`), with `Ctrl+Alt+Enter` to replace all.

### Images, Alignment, and Side-by-Side Columns

Insert images via file picker, clipboard paste, or drag-and-drop; Marklore copies them into `assets/` next to the note and writes a relative path (up to 20 images per batch, 32 MB each, 64 MB total; animated GIFs stay animated, and high-DPI metadata is respected).

- Select an image in Edit mode to drag its side handles to resize proportionally, align left/center/right in the small toolbar below it, or drag it beside another image or paragraph to form an inline image row or multi-column `<div class="columns">` layout (drag the divider between columns to adjust widths). Unmodified images stay plain `![alt](path)`; resized, aligned, or multi-column layouts write clean, portable HTML that renders in GitHub, VS Code, and exports.
- Remote `http(s)` images are never fetched automatically; local images outside the open note's folder or library ask for explicit one-time or folder-scoped authorization.

---

## 5. Equations, Code, Diagrams, and Tables

### Formulas, `\tag`, and Cross-Equation References

Marklore renders TeX math natively through **RaTeX** and draws vector glyphs from the bundled KaTeX fonts through the system's text engine (DirectWrite on Windows)—crisp at every display scale and optically scaled to match serif or sans body text. Supported delimiters include `$...$`, `$$...$$`, `\(...\)`, `\[...\]`, and multi-line environments (`align`, `align*`, `aligned`, `equation`, `equation*`, `gather`, `gather*`, `gathered`, `multline`, `multline*`).

```markdown
<a id="eq-ft"></a>

$$
\hat{f}(\omega) = \int_{-\infty}^{\infty} f(t) e^{-i \omega t} \, dt \tag{1}
$$

As shown in [equation (1)](#eq-ft), the transform is linear.
```

- **Math inside tables**: vertical bars inside `$...$` in table cells (such as `$|x|$`, `$\|f\|_2$`, or `$a \mid b$`) are never mistaken for Markdown column dividers.
- **Equation numbering and cross-equation references**: RaTeX implements KaTeX-compatible TeX math layout rather than a full TeX engine, so arbitrary LaTeX packages, document-wide custom macro definitions, and automatic `\label` / `\eqref` counter assignment without `\tag` are not supported. **Explicit equation numbering and cross-equation references work natively**: add `\tag{1}` (or `\tag*{…}`) to a display equation (Marklore keeps the formula centered and aligns the tag to the right margin), place `<a id="eq-…"></a>` above the equation—or right-click any display equation and choose **Copy link to here**—and link to `#eq-…` (or `Other%20Note.md#eq-…`). Equation references scroll smoothly on click (`Alt+←` returns), pop up a live hover preview of the target equation (which you can pin into a floating window), track incoming backlinks, and render as Unicode math symbols rather than raw TeX backslashes in the Outline when `Anchors in the outline` is enabled.

### Code Blocks, Mermaid Diagrams, Diffs, and Tables

- **Code and Mermaid**: fenced code blocks support syntax highlighting, line wrapping, and one-click code-only copy. Fenced `mermaid` blocks render theme-matched vector diagrams; tall diagrams cap cleanly with an enlarge button in the corner that opens a full-window viewer (`25%–400%` wheel/trackpad zoom, drag to pan, `0` to fit, `Esc` to close).
- **Diff and patch files**: turn on `Settings → System & updates → Other formats: diff / patch` to open `.diff` and `.patch` files (`git diff` and `git format-patch` output) as read-only foldable per-file sections with an automatic outline.
- **Tables**: choose **Soft cards**, **Simple rules**, or **Classic grid** and **Fit content** or **Full text width** under `Settings → Reading & typography`. Wide tables scroll horizontally inside their own frame rather than breaking the reading column, and the `↕` button at the end of each column header sorts the rows: ascending, descending, then back to the original order (including cells containing formulas or inline icons). Sorting changes only the view, not the file.

---

## 6. Tabs, Navigation, Links, Pinned Previews, and Backlinks

### Tabs, Section Folding, and Smooth Scrolling

- **Tabs and tab groups**: tabs narrow automatically so twenty-plus open notes remain readable in a standard window; resting the pointer on an inactive tab for half a second previews its full title, path, dirty state, and last reading position without switching tabs. Right-click tabs to create collapsible colored **tab groups** (new notes opened from links inside a group inherit that group).
- **Where a note opens**: in a new tab by default. With `Settings → Navigation & files → Opening notes` set to **Current tab**, it takes the place of the note in front and keeps its tab position and group; `Alt+←` brings the earlier note back where you left it. A note with unsaved changes keeps its tab. `Ctrl+click`, middle-click, and `Ctrl+Enter` (on a selected note or link) open a new tab with either setting.
- **Curtain-style `#` section folding**: in Read mode, click the triangle or vertical rail beside a heading (or press `Alt+Shift+[` / `Alt+Shift+]`) to fold or unfold sections level by level. A single leading `#` title acts as the page header while `##` and deeper headings form the foldable outline; left-margin guide rails bend smoothly into horizontal rules (`---`).
- **History and smooth scrolling**: `Alt+←` / `Alt+→` (and mouse side buttons) navigate jump history across tabs, links, and outline clicks, and reopen a note that another one replaced; a tab you close yourself leaves the history (`Settings → Navigation & files` controls breadcrumb visibility and single-tab vs all-tabs history). `Settings → Reading & typography → Smooth scrolling` synchronizes trackpad, wheel, and scrollbar motion to the display refresh rate (or can be switched to trackpad-only or off for zero-smoothing input).

### Hover Preview, Pinned Floating Windows, and Backlinks

- **Hover and pinned previews**: hover a local Markdown link for ~0.7 s (configurable to **Hover with Ctrl held** or **Off** in `Settings → Reading & typography → Link preview`) to inspect the target note or anchor in a floating card with an independent `Preview text size` (`4–36 px`, default `18 px`; also adjustable from the card footer or `Ctrl+=`/`Ctrl+-`/`Ctrl+0`/`Ctrl+wheel` while focused), scrolling, text selection, and folding. Click **Pin preview** at the top of the card—from a hovered link, library search (`Space` / `Ctrl+P`), or a backlink entry—to pin it as a movable, resizable floating reference window while you continue reading or writing.
- **Backlinks and paragraph anchors**: Marklore indexes links across all opened library folders and displays a citation count badge beside every linked note title (in a note without headings, its first text), section heading, definition, or anchored equation. Hover or click the badge to read each citing note, section, and sentence (click to jump, `Alt+←` to return).
- **Linking without typing paths**: right-click any heading, paragraph, list item, or display equation and choose **Copy link to here** (generating `<a id="…"></a>` when needed; `Ctrl+Z` undoes it even in Read mode). Pasting into another note automatically rewrites the clipboard link into a clean relative path; pressing `Ctrl+K` filters notes, headings, and `◇` anchors interactively. `Settings → Navigation & files → Anchors in the outline` can show headings only, referenced anchors (default), or all anchors.

---

## 7. Appearance, Fonts, and Settings

Click the sliders icon in the toolbar to open **Settings**, with instant keyword search across options and `(i)` tooltips:

| Section | Key Options |
| --- | --- |
| **Appearance & layout** | Light / dark theme, interface language (system default / 中文 / English), interface font, left / right / hidden placement for Folder tree and Outline, folded tab group counts, high-DPI text rendering mode |
| **Reading & typography** | Paired reading fonts, font weight, reading density and column width, table style & width, Read-mode selection format bar, link preview trigger, smooth scrolling, CJK-adjacent bold/italic |
| **Edit** | WYSIWYG in-place editing toggle, literal typing, formula editing (popover vs inline), synchronized Source split pane, default YAML properties and update-modified-time-on-save |
| **Navigation & files** | Folders excluded from search, folder index excerpt display, anchors in the outline, breadcrumb bar, opening notes in a new or the current tab, back/forward history scope |
| **AI assistant** | Per-library AI read permissions, one-click Claude Code / Codex MCP connection, JSON config copy for other MCP clients |
| **System & updates** | Version & SHA-256 self-update, close-to-tray & start-in-tray, Windows "Open with" registration, `.diff` / `.patch` viewer, Portable Mode, active data folder, sample library |
| **Keyboard shortcuts** | All keyboard shortcuts, grouped by where they work |

### Bundled and On-Demand Reading Fonts

Source Serif 4 and the KaTeX math fonts ship inside `Marklore.exe`; Chinese, interface, and code text use system fonts such as Microsoft YaHei, Segoe UI, and Consolas (JetBrains Mono when it is installed), so nothing is downloaded on first launch. Exported files can carry JetBrains Mono for code. Optional CJK and book font packs—**Noto Serif SC** (Source Han Serif), **Noto Sans SC**, **LXGW WenKai**, **Literata**, and **Maple Mono CN**—download on demand from Marklore's release feed only when you select them, verified against built-in SHA-256 digests and cached in your data folder's `fonts/` directory.

In serif pairings (Source Serif 4 or Literata with Source Han Serif), Latin lowercase x-height is optically scaled to match CJK glyphs, and Song serif CJK runs automatically receive `+100` extra weight so thin horizontal strokes balance Latin text across light/dark themes and display DPI. Locally installed fonts covering at least 99% of the 3,500 Level-1 standard Chinese characters are also grouped by style and can be paired freely with any installed Latin face.

---

## 8. Single and Multi-Note Export

Exporting uses the latest content of open tabs (including unsaved drafts) without modifying your `.md` files or silently overwriting existing exports:

- **Single note** (toolbar **Export**):
  - **Export PDF…**: clean light-theme print layout with nested heading bookmarks and clickable web/mailto links. By default all folds open for printing, or you can opt to keep closed sections folded. The paper size (A4, Letter, or B5) is under **Advanced**. PDF export prints through Google Chrome or Microsoft Edge (on macOS also Chromium), so one of them must be installed.
  - **Export HTML…**: a single self-contained offline `.html` file embedding styles, subsetted downloaded fonts (only glyphs actually used), vector formulas, Mermaid diagrams, and authorized local images—while keeping `#` section folds, `<details>` blocks, and the collapsible table of contents interactive.
- **Multiple notes / batch export** (toolbar **Export** → **Select multiple…**, folder tree right-click **Export folder…** / **Export with subpages…**, or tab group right-click **Export group…**):
  1. **Merged PDF** (up to 200 notes, 96 MB output cap): one bookmarked PDF across all selected notes, with optional **Start each note on a new page**.
  2. **Merged Standalone HTML** (up to 200 notes, 96 MB output cap): one offline `.html` file with a unified outline; tick **One note at a time** to turn it into a browser e-book that flips pages via the outline and cross-note links while still printing all notes completely.
  3. **HTML folder or `.zip`** (up to 5,000 notes, 1 GB total output cap): uncheck **Pack into a single file (embed images & fonts)** to write one `.html` file per note plus a navigation home page to a folder, or tick **Package as .zip archive** and click **Export HTML…**.

---

## 9. Saving, Safety Limits, Shortcuts, and Troubleshooting

### Saving, Backups, and Current Limits

Only explicit saves (`Ctrl+S` / `Ctrl+Shift+S` or confirmed tree/review writes) touch your Markdown files, writing atomically via same-directory temporary files and keeping pre-overwrite backups inside your local data folder (backups do not expire automatically; clean them up periodically and never publish your data folder, as it holds plain-text recovery drafts). Workspace tabs and unsaved drafts checkpoint periodically to your local session file for crash/restart recovery.

| Feature | Current Limit |
| --- | --- |
| Opening & editing a single note | 128 MB |
| Open note tabs & tab groups | 100 open (and session-restored) note tabs; 100 tab groups |
| Library search, backlinks, & link-rewrite walk | 5,000 notes and 20,000 folders per walk (up to 2 MB per indexed note; up to 50 notes and 50 hits per note in search; up to 200 excluded folders) |
| Image insertion & local image display | 20 images per batch, 32 MB per inserted image, 64 MB per batch (64 MB per displayed local image) |
| Single-file HTML / PDF export (single or merged) | Up to 200 notes when merging; 96 MB output cap and 500 embedded images (20 MB per exported image) |
| Multi-note HTML folder / `.zip` export | Up to 5,000 notes (1 GB total output cap) |

Local `.md` links open inside Marklore; common attachment types (PDF, Office documents, images, audio/video, archives) open in the system default app after safety checks. Executables, scripts, shortcuts (`.exe`, `.bat`, `.ps1`, `.lnk`, etc.), and direct `\\server\share` UNC paths are never launched from note links (mapped drive letters such as SSHFS-Win and rclone drives work normally).

### Keyboard Shortcuts

The full page is `Settings → Keyboard shortcuts`, with the keys of your system. The search box in Settings finds a shortcut by what it does or by its keys (such as `Ctrl+B`, or `⌘B` on macOS).

| Action | Shortcut | Action | Shortcut |
| --- | --- | --- | --- |
| Open file / Open folder | `Ctrl+O` / `Ctrl+Shift+O` | Read / Edit / Source mode | `Ctrl+1` / `Ctrl+2` / `Ctrl+3` |
| New Start-page tab / Close tab | `Ctrl+T` / `Ctrl+W` | Save / Save as / Check disk changes | `Ctrl+S` / `Ctrl+Shift+S` / `Ctrl+R` |
| New note | `Ctrl+N` | Undo / Redo (works in Read mode too) | `Ctrl+Z` / `Ctrl+Shift+Z` (or `Ctrl+Y`) |
| Search all notes / Peek at hit | `Ctrl+Shift+F` / `Space` (or `Ctrl+P`) | Find / Replace / Replace all | `Ctrl+F` / `Ctrl+H` / `Ctrl+Alt+Enter` |
| Next / Previous match in note | `F3` / `Shift+F3` (or `Enter` / `Shift+Enter`) | Back / Forward in reading history | `Alt+←` / `Alt+→` (or mouse side buttons) |
| Copy as Markdown / Copy as rendered | `Ctrl+C` / `Ctrl+Shift+C` | Paste / Paste as plain text | `Ctrl+V` / `Ctrl+Shift+V` |
| Bold / Italic / Inline code / Link | `Ctrl+B` / `Ctrl+I` / `Ctrl+E` / `Ctrl+K` | Wrap or unwrap `<details>` fold | `Ctrl+Shift+D` |
| Insert footnote | `Ctrl+Alt+F` | Fold / Unfold one section level (Read mode) | `Alt+Shift+[` / `Alt+Shift+]` |
| Mark selection for AI / Save mark | `Ctrl+Alt+M` / `Ctrl+Enter` | Focus subfolder in tree / Exit focus | `Ctrl+Shift+.` / `Esc` |
| Move focused tab or tab group | `Ctrl+Shift+←` / `Ctrl+Shift+→` | Indent / Outdent lines in Source | `Ctrl+]` / `Ctrl+[` |
| Increase / Decrease / Reset body text size (1 px, reset 18 px) / Full screen | `Ctrl+=` / `Ctrl+-` (or `Ctrl+wheel`) / `Ctrl+0` / `F11` | Tree row context menu / Floating bar | `Shift+F10` / `Alt+F10` |
| Next / Previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` | Settings | `Ctrl+,` |
| Open the selected note or link in a new tab | `Ctrl+Enter` (or `Ctrl+click` / middle-click) | | |
| Next / Previous change in an AI review | `N` / `P` | Accept / Reject the change / Leave the review | `A` / `R` / `Esc` |

### Troubleshooting

| Symptom | What to Check |
| --- | --- |
| **SmartScreen or Gatekeeper blocks first launch** | Builds are currently unsigned: on Windows click **More info → Run anyway** (verify SHA-256 in `SHA256SUMS`); on macOS open **System Settings → Privacy & Security → Open Anyway**. |
| **Marklore 0.6.8 opens with an empty profile after trying 0.7.0-preview.1** | First launch of `0.7.0-preview.1` moves the Electron profile to `%APPDATA%\Marklore-Electron`. Set `FOLIO_DATA_DIR=%APPDATA%\Marklore-Electron` for 0.6.8 or see the [Release Notes](release-notes-0.7.0-preview.1.md) to restore it. |
| **Startup prompts to close Electron Marklore or reports both profile folders exist** | Quit Marklore 0.6.8 (including its tray icon) and click Retry; if both `%APPDATA%\Marklore` (Electron) and `%APPDATA%\Marklore-Electron` exist, move or rename one manually so neither is overwritten. |
| **Local image does not display** | Verify the relative path under `assets/`; if the image sits outside the note's folder and library, use the explicit authorization prompt shown on the placeholder. |
| **Conflict bar appears above an open note** | Another program modified the file on disk while you had unsaved edits; choose **Load disk version**, **Save my copy as…**, or **Keep editing**. |
| **Formula shows a source error box** | Check for unsupported macros or unclosed braces within RaTeX / KaTeX math syntax; in the floating formula popover, the last valid formula remains rendered while the error is explained below. |
| **Marklore stays running after closing the window** | On Windows, check `Settings → System & updates → Stay in the tray when the window closes`, and use **Quit Marklore** from the system tray icon to exit completely. On macOS, closing the window keeps the app in the Dock; choose **Marklore → Quit Marklore** (`⌘Q`) to exit. |

When reporting an issue, include your Marklore version, OS build and display scale, reproduction steps, and a minimal synthetic `.md` snippet—never attach personal notes or your `%APPDATA%\Marklore` / `~/Library/Application Support/Marklore` data folder.
