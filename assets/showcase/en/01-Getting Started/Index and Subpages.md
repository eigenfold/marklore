# Index and Subpages

> This page shows: the folder row that stands for a hidden `_目录.md`, editing an index page in place, full keyboard navigation of the Start page and the folder tree, subpage levels, the breadcrumb, the one-name model and focusing on a folder.

By default a folder lists its subfolders first, then its files by name. As soon as a folder contains `_目录.md` (the index file Marklore creates; `SUMMARY.md` is also recognized), the folder tree on the left follows the order and indentation of that index list exactly.

## Folder Rows and Editing the Index in Place

In the folder tree, `_目录.md` **does not take up a row of its own**: the folder row itself is the way into the index.

- **Opening and creating an index**: point at a folder row or select it with the keyboard, and an **Open contents** icon appears on the right (click it to open the index page). If a folder has no `_目录.md` yet, open the generated view and click **Create index file**.
- **Editing and arranging in place**: switch the index page to Edit mode (`Ctrl+2`) and edit its text, properties and headings like any note (the outline on the right follows along). You can also drag entries, change a subpage's indent with `Alt+Shift+←/→` or `Tab`/`Shift+Tab`, move entries with `Alt+↑/↓`, rename with `F2`, or click **Add to index** in the **Not in the index** list at the bottom.
- **Full keyboard navigation**: the Start page (`Ctrl+T`), index pages and the folder tree all support the arrow keys, `Tab`, `Enter`/`Space` to open, and `Shift+F10` (or the Menu key) for the right-click menu.
- **Excerpts and nested folders**: by default each entry shows the first sentence of its note below the title; you can change this to "On hover" in `Settings → Navigation & files → Folder index excerpts`. Entries that point to a subfolder expand in place.

## Subpages and the Breadcrumb

In `01-Getting Started/_目录.md` this page is indented under [Welcome to Marklore](Welcome%20to%20Marklore.md), which makes it a **subpage** of that note. Two things to note:

- The subpage file still sits in the same folder, so image paths and relative links are not affected by changing its level.
- A one-line **breadcrumb** always sits at the top of the note (and of the index page): click any level to go to that index or note, and click or hover the `›` after it to move sideways between entries at the same level.

## One Name per Note and the File Tree

In Marklore a note has exactly one name: its leading level-1 heading (`# …`).

| Where you change it | What follows along | Can it be undone? |
|---|---|---|
| `F2` in the folder tree | File name, level-1 heading, `title` property, index entry, links across the library and `#heading` anchors | Undo the last rename or move in one step |
| Edit the level-1 heading and press `Ctrl+S` | The file is renamed, and the index entries and links pointing to it are updated | The notice at the bottom has an "Undo" button |
| Right-click a folder, "Unify names…" | Preview a list of differences first, then align file names, headings and index text in one go | Everything is backed up first and can be undone at once |

When the library is very large and you want to concentrate on one topic, right-click a folder and choose **Focus this folder** (or press `Ctrl+Shift+.`): the folder tree temporarily shows only that folder, and `Esc` brings back the whole library. For folders that hold experiment data or build output, right-click and choose **Leave out of search & backlinks** to grey them out in the tree and leave them out.

## Try it

1. Select the `01-Getting Started` folder row in the folder tree, press `Shift+F10` to see the folder menu, then click the **Open contents** icon on the right of the row.
2. On the index page, press `Ctrl+2` for Edit mode and use `Alt+Shift+←` and `Alt+Shift+→` to promote and demote an entry (then press `Ctrl+Z` to put it back).
3. Click `01-Getting Started ›` in the breadcrumb at the top of this page and switch to another note in the same-level menu.
4. Right-click `01-Getting Started` and choose **Focus this folder** (or press `Ctrl+Shift+.`); check that the sidebar narrows to this section, then press `Esc` to restore it.
5. Hold `Ctrl` while hovering over different notes in the folder tree to bring up the sidebar preview card.
