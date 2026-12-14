# Links and Backlinks

> This page shows: relative and `<>` links, the `Ctrl+K` link picker, `<a id>` anchors on any paragraph and undo in Read mode, one peek card for hover, search and backlinks that you can pin, anchors in the outline, and repairing broken links.

Notes link to each other with standard relative Markdown links. In Edit or Source mode, select some text and press `Ctrl+K` to open the floating link box, which filters the library's notes and heading anchors as you type. Rest the pointer on any local link for about 0.7 seconds to preview its target in a floating card without leaving the page.

## Ways to Write a Link

- A plain relative link: [Welcome to Marklore](Welcome%20to%20Marklore.md)
- A link to a particular section heading: [Definition of the Fourier transform](../02-Science%20and%20Typesetting/Fourier%20Analysis.md#definition-of-the-fourier-transform)
- Angle brackets around a path with spaces: [Index and Subpages](<Index and Subpages.md#one-name-per-note-and-the-file-tree>)
- Links to a formula or theorem anchor in another note: [Parseval's identity](../02-Science%20and%20Typesetting/Fourier%20Analysis.md#eq-parseval) and [the main result of the convolution theorem](../02-Science%20and%20Typesetting/Convolution%20Theorem.md#thm-conv)

## Paragraph Anchors, Backlinks and Pinned Peeks

<a id="def-backlink"></a>
**Definition (backlinks and anchors).** When one note links to a heading or an `<a id="…"></a>` anchor in another note, Marklore indexes the source note, the section it is in and the sentence that holds the link. A count badge appears to the right of the target note's title, of a section heading, or of an anchored paragraph; hover or click it to see every source, step between them with the up and down buttons, and press `Alt+←` to go back.

- **An anchor on any paragraph in one step**: right-click any heading, list item, formula or paragraph and choose **Copy link to here**. If there is no anchor yet, a dialog opens with one filled in and inserts `<a id="…"></a>`; pasting the link into another note turns it into a relative path. If you did this by mistake, press `Ctrl+Z` right away in Read mode.
- **One peek card for search and backlinks, which you can pin**: in library search results (`Ctrl+Shift+F`) or the backlinks list, press `Space` or `Ctrl+P`, click the eye icon, or hover with `Ctrl` held to open the same live peek card beside the list with the match highlighted. Click the **Pin preview** pin at the top of the card and the reference stays on screen while you move the focus or keep going through the list.
- **Anchors in the outline**: set `Settings → Navigation & files → Anchors in the outline` to "All anchors" and the **Outline** on the right lists every anchored definition on this page with a `◇`.

## Broken Links and Repairing Them

If another tool (a script or a file manager, say) renames or deletes a note behind Marklore's back, Marklore does not guess and rewrite your files. It marks the affected links with a red dashed underline instead, like this example left broken on purpose:

- A broken link: [Missing draft](Nonexistent%20Note.md)

In Read mode, right-click the red dashed link and choose **Repair link…**. The dialog lists files that were recently renamed or moved as candidates (all of it works with `Tab`, the arrow keys and `Enter`), or lets you remove the link or create the missing note.

## Try it

1. In Edit mode, select any word and press `Ctrl+K`, type a keyword in the link box to filter the library's notes, then press `Esc` to cancel.
2. Hover over "[Definition of the Fourier transform](../02-Science%20and%20Typesetting/Fourier%20Analysis.md#definition-of-the-fourier-transform)" above for about 0.7 seconds to open the preview card, click **Pin preview** at the top of the card to keep it beside you, then close it.
3. Right-click the `def-backlink` definition paragraph on this page and choose **Copy link to here**, then press `Ctrl+Z` to try undo in Read mode.
4. Set `Settings → Navigation & files → Anchors in the outline` to "All anchors" and look for `◇ Definition (backlinks and anchors)` in the outline on the right.
5. Right-click the red dashed "[Missing draft](Nonexistent%20Note.md)" and choose **Repair link…** to see the candidate list (click Cancel to keep the demo as it is).
6. Open [Fourier Analysis](../02-Science%20and%20Typesetting/Fourier%20Analysis.md), hover over the backlink badge next to its title, and press `Space` or open the peek card to see the source sentences.
