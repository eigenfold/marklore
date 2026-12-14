# Welcome to Marklore

> This page shows: the Read, Edit and Source modes, input rules and `Ctrl+E`, curtain-style section folding, task lists, remembered colors and undo in Read mode, smart paste and `Ctrl+Shift+V`, the `Ctrl+T` Start page, and find and replace in Edit, Source and the split view.

Marklore is a local Markdown desktop app for long-form writing and science and engineering notes. Use the switch at the top right, or `Ctrl+1`, `Ctrl+2` and `Ctrl+3`, to move instantly between **Read**, **Edit** and **Source** mode. The scroll position of the note, the outline and the source is kept when you switch modes and when you restart.

## Editing in Place and Input Rules

In Edit mode (`Ctrl+2`) the formatted note is the editing canvas: you type wherever the cursor is. Typing `**bold**`, `*italic*`, `~~strikethrough~~`, `` `inline code` `` (or selecting text and pressing `Ctrl+E`) and `$E=mc^2$` turns into that format on the spot. At the start of a paragraph, `# `, `- `, `1. `, `[ ] ` and `> ` followed by a space turn the line into a heading, a list, a task or a quote.

**Tip:** if you write Chinese or Japanese, turn on `Settings → Reading & typography → Bold and italic beside CJK text` so that bold text ending in CJK punctuation right before a character, such as `**注意：**正文`, still renders as bold.

## Curtain-Style Section Folding and the Outline

Move the pointer to the left margin or next to a heading, then click the fold triangle or the vertical rail to the left of the heading: the section rolls up smoothly like a curtain, its content fading out. <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>[</kbd> and <kbd>]</kbd> fold and unfold one level at a time, while the **Outline** on the right keeps the current section highlighted; click an outline entry to scroll there (this works in Source mode too). The end of this section shows the rail at work: it bends into the horizontal rule below.

---

## Task Lists and Colors

Here is a 20-minute starter checklist (read-only in Read mode; in Edit mode you can tick the boxes or continue the list with input rules):

- [x] Expand the `01-Getting Started` section in the folder tree on the left
- [x] Press `Ctrl+2` for Edit mode and try `**bold**`, inline code with `Ctrl+E`, and the formula `$a^2 + b^2 = c^2$`
- [ ] In Read mode, select some text and give it a highlight or a text color from the selection format bar or the color panel
- [ ] Right-click a tab at the top and put it in a colored tab group

Marklore supports standard highlights and text colors: <mark style="background-color: #f2d878">yellow highlight</mark>, <mark style="background-color: #bde0bf">green highlight</mark>, <mark style="background-color: #bddcee">blue highlight</mark>; <span style="color: #b23c36">crimson emphasis</span>, <span style="color: #28704a">pine green notes</span>, <span style="color: #286ba0">cobalt remarks</span>; and even <mark style="background-color: #f2d878"><span style="color: #b23c36">a highlight and a text color together</span></mark>. It also supports <u>underline</u>, superscript x<sup>2</sup>, subscript H<sub>2</sub>O and keys such as <kbd>Ctrl</kbd>+<kbd>S</kbd>.

- **Remembered colors and keyboard color picking**: your most recent highlight and text colors are remembered and shared across tabs; the color panel works fully from the keyboard with the arrow keys, `Tab`, `Enter`/`Space` and `Esc`.
- **`Ctrl+Z` in Read mode too**: after adding a property or using "Copy link to here" from the right-click menu in Read mode, press `Ctrl+Z`/`Ctrl+Y` to undo or redo it.

## Copy and Paste, the Start Page, and Find and Replace

1. **Smart rich-text paste and plain-text paste**: content copied from a web page, Word or another editor is cleaned of stray styling and keeps its structure when pasted in Edit mode; pasting a web address over selected text turns the text into a link; `Ctrl+Shift+V` pastes plain text. When copying, `Ctrl+C` gives clean Markdown source and `Ctrl+Shift+C` copies formatted HTML along with plain text.
2. **Start page (`Ctrl+T`) and tab groups**: click `+` in the toolbar or press `Ctrl+T` to open the Start page, where you can browse recent notes and the folded index entirely from the keyboard. Hover over a tab for half a second to preview it; right-click a tab to put it in a colored **tab group**.
3. **Find and replace in Edit, Source and the split view**: in Edit mode, in **Source** mode (`Ctrl+3`), or in the two-pane view with **Show the source pane in Edit mode**, press `Ctrl+F` for the find bar (`Ctrl+H` opens replace as well). It supports match case (`Aa`), whole word and regular expressions (`.*`), and `Ctrl+Alt+Enter` replaces all. Source mode also has `Ctrl+]`/`Ctrl+[` to indent whole lines, smart `Home`, and `Shift+PageUp/PageDown`.

## Try it

1. Press `Ctrl+2` for Edit mode, select a technical term and press `Ctrl+E` to make it inline code, then add `[ ] Try a task` at the end of the task list.
2. Hover to the left of the "Editing in Place and Input Rules" heading and click the vertical rail to fold the whole section, then press `Alt+Shift+]` to unfold it.
3. In Read mode (`Ctrl+1`), select a phrase and apply a highlight; select another phrase to see the remembered color, and try driving the color panel with the arrow keys and `Enter`.
4. Press `Ctrl+3` for **Source** mode, press `Ctrl+F` and search for `highlight`, click a section in the outline on the right to jump back to the top, then press `Ctrl+1` and check that the position is kept.
5. Press `Ctrl+T` to open the Start page, browse with the arrow keys, then close the new tab.
