# Marklore 0.7.0-preview.4 Release Notes

English · [简体中文](#marklore-070-preview4-预览版发布说明)

A page of keyboard shortcuts, note previews in more places, images you can edit and move in folds, steadier scrolling, and many fixes for saving, renaming, lists, search and export.

## What's New

- **Keyboard shortcuts in one place**: `Settings → Keyboard shortcuts` lists the shortcuts by area, with the keys of your system. The search box in Settings finds one by what it does or by its keys, such as `Ctrl+B` (`⌘B` on macOS).
- **Preview a note before opening it**: hold `Ctrl` (`⌘` on macOS) over a note on the start page, an index page, in the link picker, the link repair dialog, the breadcrumb menus, the AI marks panel or the proposals menu.
- **Images in folds, quotes and lists**: an image there can now be resized, aligned, captioned and replaced in place. An image can also be dragged into, within and out of an open fold.
- **Tables**: bold, italic, strikethrough and code now apply to all selected cells, and cells copied from a spreadsheet paste as their text instead of a picture.
- **Source view**: it scrolls while you select past its edge, keeps the indent on `Enter`, pastes as plain text with `Ctrl+Shift+V`, and takes the caret and the selection along when you switch between Edit and Source.
- **Highlight and text colour**: both now also work when the whole note is selected with `Ctrl+A`.
- **Start page and index pages**: both show their notes with the same rows, counts and size, and the start page now also follows changes made by other programs while it is open.
- **Index pages by name**: tabs, the window title, recent notes and exports show a folder's heading or name instead of `_目录.md`.
- **Returning to your place**: Back also returns past the Start tab, and both panes of the split reopen where you left them.
- **AI marks**: when a marked passage was reworded or removed, the panel and the mark's card say so and keep the original quote.
- **AI assistants on Windows**: the installer and the portable archive now contain a small separate program for AI connections, `marklore-mcp.exe`, which new connections use. Updating from an earlier preview inside the app does not add it: run the installer once, or unpack the new archive over a portable copy. Existing connections keep working either way.

## Smoother

- Wheel scrolling answers sooner and stays even across mice and touchpads.
- Clicking a heading in the outline lands on it without a jump, and selecting text keeps up with the pointer.
- Opening and closing a section keeps its guide lines and rows in place.

## Fixed

- **Saving**: editing a list, a quote or a fold leaves the parts you did not touch as they were written, including hidden link definitions, numbering and blank lines.
- **Links, code and math on a larger selection**: adding a link to several blocks, or using Code or Math after `Ctrl+A`, no longer replaces the text.
- **Toolbar**: the two formula buttons open the formula box ready for typing, and after a divider added at the end of a note, a list item or a quote you go on typing below it.
- **Caret**: Up and Down keep their column across shorter lines, and the arrow keys, `Backspace` and `Delete` treat an emoji or accented letter as one character.
- **Enter**: adding a task above a finished one keeps its tick, and a row added at the end of a sorted table goes to the end.
- **Renaming, moving and deleting**: open tabs, unsaved text and undo follow notes through renames, also when another program renames or replaces a file; a notice now says what a rename really changed.
- **Library panel**: after you delete a note, the one that takes its place is selected; the keys go on working in the panel after a deletion or a rename; a name being typed waits while you use another window; folding one of the library's top folders, or changing the panel's width, no longer leaves text in the open note that cannot be clicked; and `Ctrl+Shift+.` shows only the selected folder on Windows too.
- **Images**: when an image file in the library changes, the open note shows the new picture, and text typed in an image's box is kept when you save or leave the note.
- **Find and search**: the find bar counts in the view that is shown, and `Enter` in the library search waits for its own results.
- **Links**: a missing note is looked up from the note that links to it, and link targets with encoded paths are recognized.
- **Tags**: a new `tags` or `aliases` property is written as a list, and a `#` inside a quoted property is read as text.
- **Export**: folds, columns, footnotes and raw HTML inside lists and quotes are exported whole, and the export of a single note can be cancelled.
- **Input methods**: saving, leaving Source or cancelling a composition no longer duplicates or loses text.
- **Dialogs**: in a low window the title and the buttons stay in view while the rest scrolls.
- **Windows setup and updates**: with this version's installer, and for updates from this version on, an installation, update or removal that was interrupted can be repeated safely, and only files that Marklore put there are deleted.
- **macOS**: letters typed in the link box, the insert forms and the dialogs now arrive.

## Install or Update (Windows 10 / 11, x64)

- **From an earlier 0.7.0 preview**: open `Settings → System & updates → Version` and click **Check for updates**. Your settings, tabs and drafts stay as they are.
- **New installation**: use the installer (`Marklore-Setup-v0.7.0-preview.4-x64.exe`) or the portable archive (`Marklore-v0.7.0-preview.4-win-x64-portable.zip`). Neither needs administrator rights.
- **From Marklore 0.6.8 (Electron)**: the first launch moves the old profile folder. Read [Profile Migration and Running 0.6.8 Alongside](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#profile-migration-and-running-068-alongside) first.

The build is not code-signed, so Windows SmartScreen may warn on first launch: choose **More info → Run anyway**. Checksums are in `SHA256SUMS-v0.7.0-preview.4.txt`.

## Install on macOS (Apple Silicon, macOS 13 or newer)

1. Download `Marklore-v0.7.0-preview.4-macos-arm64.dmg`, open it, and drag **Marklore.app** to **Applications**.
2. Because this preview build has no Apple signature, macOS refuses the first start. After trying to open it once, open **System Settings → Privacy & Security**, scroll down to the Security section, and click **Open Anyway**.

The macOS build is still an early preview: it is built and started on GitHub's Macs, but has had little use by hand. Intel Macs are not included and can continue using the `0.6.x` (Electron) builds.

The [known limits of 0.7.0-preview.1](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#known-limits-in-070-preview1) still apply.

---

# Marklore 0.7.0-preview.4 预览版发布说明

[English](#marklore-070-preview4-release-notes) · 简体中文

新增快捷键一览；更多地方可以预览笔记；折叠块里的图片可以编辑和移动；滚动更稳；并修复了保存、重命名、列表、搜索和导出方面的许多问题。

## 更新内容

- **快捷键一览**：`设置 → 快捷键` 按类别列出快捷键，按键随系统显示。在设置的搜索框里输入功能名称或按键（如 `Ctrl+B`，macOS 为 `⌘B`）都能找到。
- **打开前先预览笔记**：在起始页、目录页、链接选择框、链接修复对话框、路径菜单、AI 标记面板和 AI 提议菜单里，按住 `Ctrl`（macOS 为 `⌘`）指向一篇笔记即可预览。
- **折叠块、引用和列表里的图片**：现在可以直接调整大小、对齐方式和图注，也可以更换图片。图片还可以拖进、拖出展开的折叠块，或在其中移动位置。
- **表格**：粗体、斜体、删除线和代码会应用到选中的全部单元格；从电子表格复制的单元格会粘贴为其中的文字，不再变成图片。
- **源码视图**：拖选超出边缘时会自动滚动；按 `Enter` 保留缩进；`Ctrl+Shift+V` 粘贴为纯文本；在编辑与源码之间切换时，光标和选区会一起带过去。
- **高亮和文字颜色**：用 `Ctrl+A` 选中整篇笔记后也能使用。
- **起始页和目录页**：两处的笔记列表使用相同的行样式、计数和字号；起始页打开时，现在也会随时反映其他程序所做的改动。
- **目录页显示名称**：标签页、窗口标题、最近笔记和导出中显示文件夹的标题或名称，不再显示 `_目录.md`。
- **回到原来的位置**：后退可以越过起始页回到笔记中的位置；重启后，分栏的两侧都停在离开时的地方。
- **AI 标记**：标记的文字被改写或删除后，面板和标记卡片会说明，并保留当时标记的文字。
- **Windows 上的 AI 助手**：安装包和便携压缩包新增了专供 AI 连接的小程序 `marklore-mcp.exe`，新建立的连接会使用它。从较早的预览版在应用内更新时不会带上它：安装版请运行一次安装包，便携版请用新压缩包覆盖解压。不论是否补上，已有的连接都继续可用。

## 更流畅

- 滚轮滚动响应更快，在不同鼠标和触控板上表现一致。
- 点击大纲标题会准确停在标题处，不再跳动；拖选文字时选区能跟上指针。
- 展开和收起章节时，引导线和各行保持在原位。

## 修复

- **保存**：编辑列表、引用或折叠块时，没有改动的部分保持原来的写法，包括隐藏的链接定义、编号和空行。
- **对较大选区使用链接、代码和公式**：给多个段落加链接，或用 `Ctrl+A` 全选后使用代码、公式，不再把原有文字替换掉。
- **工具栏**：两个公式按钮会直接弹出公式编辑框，可以马上输入；在笔记、列表项或引用的末尾插入分割线后，光标停在线的下方。
- **光标**：上下移动经过较短的行时保持原来的列；方向键、`Backspace` 和 `Delete` 把一个表情符号或带重音的字母当作一个字符。
- **回车**：在已完成的任务上方新增任务时，原任务的勾选不会丢失；在排序后的表格末行新增的行会放在表格末尾。
- **重命名、移动和删除**：打开的标签页、未保存的文字和撤销都会跟随笔记，其他程序重命名或替换文件时也一样；提示会说明重命名实际改动了什么。
- **笔记库面板**：删除笔记后，会选中补上来的那一篇；删除或重命名之后，键盘可以继续在面板里操作；正在输入的名称在你使用其他窗口时会保留；折叠笔记库的顶层文件夹或调整面板宽度后，已打开笔记里的文字不再出现点不中的情况；`Ctrl+Shift+.`（只显示选中的文件夹）在 Windows 上也能用了。
- **图片**：笔记库里的图片文件改变后，已打开的笔记会显示新图片；在图片框里输入的文字，在保存或离开笔记时会保留。
- **查找与搜索**：查找栏按当前显示的视图计数；在笔记库搜索中按 `Enter` 会等待本次搜索的结果。
- **链接**：缺失的笔记会从引用它的笔记出发查找；能识别经过编码的链接路径。
- **标签**：新添加的 `tags`、`aliases` 属性以列表形式写入；带引号的属性中的 `#` 按文字读取。
- **导出**：列表和引用里的折叠块、分栏、脚注和 HTML 会完整导出；导出单篇笔记时可以取消。
- **输入法**：保存、离开源码视图或取消输入时，不再重复或丢失文字。
- **对话框**：窗口较矮时，标题和按钮始终可见，其余内容可以滚动。
- **Windows 安装与更新**：使用本版安装包，以及从本版开始的应用内更新，安装、更新或卸载中断后都可以放心重做，并且只会删除 Marklore 自己放入的文件。
- **macOS**：在链接框、插入表单和对话框里输入的字母现在可以正常录入。

## 安装与更新（Windows 10 / 11，x64）

- **从较早的 0.7.0 预览版更新**：打开 `设置 → 系统与更新 → 版本`，点击**检查更新**。设置、标签和草稿保持不变。
- **全新安装**：使用安装包（`Marklore-Setup-v0.7.0-preview.4-x64.exe`）或便携压缩包（`Marklore-v0.7.0-preview.4-win-x64-portable.zip`），均无需管理员权限。
- **从 Marklore 0.6.8（Electron 版）升级**：首次启动会移动旧的配置目录，请先阅读[配置目录迁移与 0.6.8 并存说明](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#配置目录迁移与-068-并存说明)。

程序未做代码签名，首次启动时 Windows SmartScreen 可能提示，请选择**更多信息 → 仍要运行**。校验值见 `SHA256SUMS-v0.7.0-preview.4.txt`。

## 安装（macOS，Apple Silicon / macOS 13 及以上）

1. 下载 `Marklore-v0.7.0-preview.4-macos-arm64.dmg` 并打开，将 **Marklore.app** 拖入**应用程序**。
2. 由于该预览版没有 Apple 签名，首次打开会被系统拒绝。尝试打开一次后，打开**系统设置 → 隐私与安全性**，向下滚动到“安全性”一栏，点击**仍要打开**。

macOS 版仍是早期预览：已在 GitHub 的 Mac 上完成编译与启动检查，但还没有经过充分的手动试用。暂未提供 Intel Mac 原生构建，Intel Mac 可继续使用 `0.6.x`（Electron）版本。

[0.7.0-preview.1 的已知限制](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#070-preview1-已知限制)仍然适用。
