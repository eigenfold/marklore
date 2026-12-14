---
title: Reading List and Export
created: 2026-10-15 09:30
modified: 2026-12-07 18:00
tags: [signal processing, tour, export check]
status: reading
reading_minutes: 5
topic: Fourier & Sampling
---

# Reading List and Export

> This page shows: the YAML front matter property card and adding or undoing properties in Read mode, horizontal scrolling and sorting of a wide table, library search for single characters and several words (`Ctrl+Shift+F`) with a pinned peek, and exporting one note or many (PDF, continuous or paged standalone HTML, an HTML folder and ZIP).

Note the property bar at the top of this page: in Read mode it is folded into one light line showing the date and the number of properties; click it to expand it and read or edit them. For a note without a property block, right-click in Read mode and choose **Add property** (or **Add default properties**); `Ctrl+Z` undoes it. When a note has both a `title` property and a leading level-1 heading, the page shows the title only once.

## Further Reading in Signal Processing (a Wide Table)

When a table has many columns or wide content, it scrolls sideways inside its own frame instead of overflowing the text column, and you can still click any header to sort:

| No. | Topic | Suggested chapter | Key equation | Sampling/window notes | Level | Time | Status | Notes |
|---:|---|---|---|---|---|---:|---|---|
| 1 | Fourier series | Periodic extension | $c_k = \frac{1}{T}\int_0^T f(t)e^{-ik\omega_0 t}dt$ | No leakage when the period matches | Intro | 25 min | Done | With [Fourier Analysis](Fourier%20Analysis.md) |
| 2 | Convolution and filtering | Impulse response | $y(t) = (h * x)(t)$ | Linear time-invariant systems | Basic | 30 min | Reading | With [Convolution Theorem](Convolution%20Theorem.md) |
| 3 | Nyquist sampling | Anti-aliasing condition | $f_s > 2B$ | Leave margin for the transition band | Intermediate | 35 min | To read | With [Sampling and Charts](Sampling%20and%20Charts.md) |
| 4 | Short-time Fourier transform | Leakage and windows | $\text{STFT}\{x\}(\tau,\omega)$ | Hann side lobes at -31 dB | Advanced | 45 min | Planned | Covers the time-frequency resolution trade-off |

## Library Search with a Live Peek

Marklore's library search (`Ctrl+Shift+F`) finds matches as you type, and also **matches a single Chinese or Japanese character** without needing word segmentation:

- **Single words, several words and exact phrases**: type one word (such as `window`) or several words separated by spaces (such as `Nyquist aliasing`) to list up to 3 sections and matching sentences per note; `Nyquist frequency` or `"spectral leakage"` also find exact matches across sections.
- **Peek and pin for comparison**: in the search list, press `Space` or `Ctrl+P`, or hover over a match with `Ctrl` held, to open a live peek card beside it, scrolled to the highlighted line. Click **Pin preview** at its top right to keep the reference text in view while you go on through the results.

## Exporting One Note or Many

Click **Export** at the top right of the toolbar, or start a batch export from the tree on the left or from a tab group (none of these change the original `.md` files, and none silently overwrite an existing export):

- **One note**: choose **Export PDF…** (with nested heading bookmarks) or **Export HTML…** (folded sections and `<details>` are opened, and fonts, formulas, SVG, animated GIFs and Mermaid diagrams are embedded in one offline file).
- **Several notes or a whole section**: choose **Export multiple…** in the toolbar, right-click in the folder tree and choose **Export folder…** or **Export with subpages…**, or right-click a group in the tab bar and choose **Export group…**. There are three output formats:
  1. **PDF**: one complete PDF with bookmarks, optionally with "Start each note on a new page".
  2. **Standalone HTML**: one offline HTML file; tick **Include outline**, and if you also tick **One note at a time**, the browser shows it like an e-book that turns pages through the outline and the links between notes (printing still includes every note).
  3. **HTML folder**: one `.html` file per note plus a home page for navigation (export the folder directly, or tick the option to pack it as a `.zip` and click **Export ZIP…**).

## Try it

1. Click the folded property line above the note to expand the property card; switch to Edit mode (`Ctrl+2`), try adding a property, then press `Esc` to cancel or `Ctrl+S` to save.
2. Scroll the wide "Further Reading" table left and right, and click the "Time" column header to sort.
3. Press `Ctrl+Shift+F` and search for `window` or `spectral leakage`, press `Space` to open the peek card and click **Pin preview**, then move between matches to see it follow along.
4. Click the Export button in the toolbar to see **Export HTML…**, **Export PDF…** and **Export multiple…**; in **Export multiple…**, switch between **Standalone HTML** (with **One note at a time** ticked) and **HTML folder** (with ZIP ticked) to see their options.
5. Right-click the `02-Science and Typesetting` folder in the tree on the left and try **Export folder…**.
