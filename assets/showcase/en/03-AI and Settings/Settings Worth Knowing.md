# Settings Worth Knowing

> This page sums up useful options in the desktop app's 6 settings sections, all navigable from the keyboard (including the tray, draft recovery, verified updates, `.diff`/`.patch` and the sample library entry), and the most used shortcuts as they are now.

Click the settings button at the right of the toolbar to open the settings window. Search by keyword at its top left (the search also matches the explanations behind each option's `(i)` icon); everything works from the keyboard with `Tab`, the arrow keys, `Enter` and `Esc`, and every change takes effect at once.

## The Settings Sections at a Glance

| Settings section | Options worth a look | Notes and suggestions |
|---|---|---|
| **Appearance & layout** | Interface color, interface font, where the folder browser and the outline go, folded groups show their tab count, text rendering | Each sidebar can go on the left, on the right or be hidden; on high-DPI screens, "Auto" text rendering switches to grayscale from 200% |
| **Reading & typography** | Body font (Source Serif 4 with Noto Serif SC, LXGW WenKai and others), text weight, reading style and column width, table style and width, selection format bar in Read mode, link preview, smooth scrolling, bold and italic beside CJK text | The toolbar's wide mode overrides the column width for now; "Marklore fonts" are downloaded when needed and checked against SHA-256 |
| **Edit** | Edit the note as it reads, literal typing, formula editing, show the source pane in Edit mode, new notes start with properties, default properties, update the modified time on save | With "Show the source pane in Edit mode" on you get two panes side by side (double-click to jump, and `Ctrl+F` to find within a pane) |
| **Navigation & files** | Folders left out of search, folder index excerpts, anchors in the outline, show breadcrumb, back/forward scope and buttons | "Anchors in the outline" can list headings only, only anchors that are linked to, or every anchored paragraph |
| **AI assistant** | Libraries AI may read, connect Claude Code/Codex, other AI assistants (copy setup) | Read access is granted library by library; folders you have not opened are invisible to AI |
| **System & updates** | Version and checking for updates at startup (verified with SHA-256), stay in the tray when the window closes, start in the tray at sign-in, current window (hide to tray / quit app), Markdown files, other formats: `diff / patch`, portable mode, data folder, sample library | If drafts are unsaved when you quit, Marklore offers to keep them on this computer and restores them at the next start; turning on `diff / patch` lets you review `.diff`/`.patch` files read-only; click "Open sample library" at any time to come back to this tour |

## Everyday Shortcuts

| Action | Shortcut | Action | Shortcut |
|---|---|---|---|
| Read / Edit / Source | <kbd>Ctrl</kbd>+<kbd>1</kbd> / <kbd>2</kbd> / <kbd>3</kbd> | Library search / peek at a match | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> / <kbd>Space</kbd> |
| New tab (Start page) / new note | <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>N</kbd> | Find / replace / replace all in the note | <kbd>Ctrl</kbd>+<kbd>F</kbd> / <kbd>H</kbd> / <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Enter</kbd> |
| Inline code / insert or edit a link | <kbd>Ctrl</kbd>+<kbd>E</kbd> / <kbd>Ctrl</kbd>+<kbd>K</kbd> | Fold block / insert a footnote | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd> / <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F</kbd> |
| Copy Markdown / copy as rendered | <kbd>Ctrl</kbd>+<kbd>C</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>C</kbd> | Paste as plain text / undo (in Read mode too) | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> / <kbd>Ctrl</kbd>+<kbd>Z</kbd> |
| Fold / unfold one section level | <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>[</kbd> / <kbd>]</kbd> | Focus this folder / back to the whole library | <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>.</kbd> / <kbd>Esc</kbd> |
| Save / save as / back and forward | <kbd>Ctrl</kbd>+<kbd>S</kbd> / <kbd>Shift</kbd>+<kbd>S</kbd> / <kbd>Alt</kbd>+<kbd>←</kbd> <kbd>→</kbd> | Mark for AI / save the mark | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>M</kbd> / <kbd>Ctrl</kbd>+<kbd>Enter</kbd> |
| Zoom text / reset / full screen | <kbd>Ctrl</kbd>+<kbd>+</kbd> / <kbd>-</kbd> / <kbd>0</kbd> / <kbd>F11</kbd> | Indent source lines / tree row menu | <kbd>Ctrl</kbd>+<kbd>]</kbd> <kbd>[</kbd> / <kbd>Shift</kbd>+<kbd>F10</kbd> |

## Try it

1. Open the settings window and type `bold` or `sample` in the search box at the left to see matches appear at once, along with the `(i)` explanations; try moving between sections and options with `Tab` and the arrow keys.
2. In `Settings → Appearance & layout`, move the "Outline" to the left or hide it and check that the reading area stays centered; then put it back where you like it.
3. In `Settings → Reading & typography`, switch the "Table style" (Soft cards / Simple rules / Classic grid) and watch the table borders change.
4. In `Settings → Edit`, look at "Show the source pane in Edit mode" and the "Default properties" template, with its `{title}`, `{date}` and `{datetime}` placeholders.
5. In `Settings → System & updates`, look at "Data folder", "Sample library" and the "Other formats: diff / patch" switch, and see how Marklore registers itself under the system's "Open with" without taking over your default apps.
