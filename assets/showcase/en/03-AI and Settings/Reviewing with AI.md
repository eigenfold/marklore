# Reviewing with AI

> This page shows: the disk conflict guard, what AI may read and connecting MCP in one click, AI marks on paragraphs and running them in the background, reviewing each change of an AI proposal in a rendered or source diff, and a suggested `AGENTS.md`.

Marklore notes are standard `.md` files. You can let outside AI tools read and write the folder directly: if a note has an unsaved draft in Marklore when the file changes on disk, Marklore shows a conflict bar at the top with three safe choices, **Load disk version**, **Save my copy as…** and **Keep editing**, and never drops your draft silently. Or use the built-in **MCP server**, so the AI reads only the libraries you opened to it and submits its changes as **proposals** for you to review.

![A local draft meets a change on disk and the conflict bar appears at the top](assets/ai-conflict-guard.gif)

## 1. Allow Libraries and Connect an AI Assistant

1. Open `Settings → AI assistant` and, under "Libraries AI may read", turn on the libraries the AI may access. Libraries that are off, folders left out of search and hidden folders cannot be read.
2. Under "Connect an AI assistant", click **Connect** next to Claude Code or Codex and Marklore writes the configuration for you; for other clients that support MCP, click **Copy setup** to get the JSON. The built-in MCP service runs entirely on your computer and starts no extra process.

## 2. Marks: Hand Your Change Requests to AI

In a saved note, select some text, right-click and choose **Mark for AI…** (or press `Ctrl+Alt+M`), write what you want changed, and press `Ctrl+Enter` to save:

- Marked text gets an **ochre underline**, and you can mark several places across several notes in a row. Click the underline to change or delete the mark, or to read the AI's follow-up question.
- In the toolbar's marks panel, either copy "Check the Marklore marks" to send to the AI you are chatting with, or click **Hand to a background AI** to have a background task work through the marks one by one and make proposals (the underline turns dashed while a mark is being worked on, and you can stop at any time).

![Selecting a paragraph, adding an AI mark, opening the marks panel and handing it to a background AI that makes a proposal](assets/ai-mark-run.gif)

> **Practice paragraph (try adding a mark here):** Computing the discrete Fourier transform of a long sequence takes quadratic time, so in practice fast algorithms that decimate in time or in frequency bring the number of multiplications down to linearithmic, and the input is best padded with zeros to a power of two.

## 3. Review AI Proposals: Accept or Reject Each Change

When an AI submits a proposal, a star button with a number appears in the toolbar. Once you start reviewing, a proposal bar appears above the note, with two pairs of views you can combine freely:

- **Rendered / Source**: see insertions and deletions in the formatted note (a green underline marks added text, a red strikethrough removed text, and a bar at the start of a paragraph shows the kind of change), or switch to the source diff to see the changes line by line.
- **Whole note / Changes only**: read the whole note in context, or show only the parts that changed.
- **Decide each change**: click **Accept this**, **Reject this** or **Reject this and say why…**, or **Accept all**/**Reject all**. Nothing is written to the note until every change is decided, and `Ctrl+Z` can undo it.

![Reviewing each change of an AI proposal, switching between rendered and source diffs, and giving a reason for a rejection](assets/ai-proposal-review.gif)

## 4. A Sample `AGENTS.md` for Your Library

Put the conventions below in an `AGENTS.md` at the root of your library, so formulas, links and images written by outside AI tools always fit how Marklore lays out notes:

```markdown
# Writing conventions for this library
- One topic per file; start the file with a single `# Level-1 heading`, which is the note's name.
- Link between notes with relative paths, optionally with a `#heading` or `<a id="…">` anchor.
- Put inline formulas in `$...$`; put display formulas between `$$` fences on lines of their own.
- Keep images that belong to a note in the `assets/` folder next to it.
```

## Try it

1. Open `Settings → AI assistant` and look at the "Libraries AI may read" switches, the Claude Code / Codex connection status, and the number of sessions using it.
2. Select any sentence of the "Practice paragraph" above, press `Ctrl+Alt+M` to add a mark (for example, "Rewrite as two bullet points"), press `Ctrl+Enter` to save, and look for the ochre underline.
3. Click the **Marks** button in the toolbar to open the list of marks, click the button at the bottom left that copies the prompt, or look at "Ask further…" and "Done" on a single mark.
4. If you have an AI assistant connected, ask it to read this mark and submit a proposal; then start the review and switch between "Rendered / Source" and "Whole note / Changes only", accepting changes one by one or trying "Reject this and say why…".
