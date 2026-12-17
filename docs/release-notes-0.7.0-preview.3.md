# Marklore 0.7.0-preview.3 Release Notes

English · [简体中文](#marklore-070-preview3-预览版发布说明)

The first native macOS preview (for Apple Silicon), along with fixes for editing, pasting, export, copying tables and Windows updates.

## First Native macOS Preview (Apple Silicon)

Marklore `0.7.0-preview.3` adds a native macOS build for **Apple Silicon (M1 or later)** running **macOS 13 (Ventura) or newer**.

This macOS build is an early preview: it has been built and started on GitHub's Macs, but has had little use by hand.

What differs on a Mac compared with Windows:

- **Shortcuts and menu bar**: standard `⌘` shortcuts and the macOS menu bar (`Marklore`, `File`, `Edit`, `View`, `Window`, `Help`).
- **Closing the window vs. quitting**: closing the window keeps Marklore open in the **Dock**; clicking the Dock icon brings the window back, and **Marklore → Quit Marklore** (`⌘Q`) ends the app.
- **Finder and Trash**: deleting a note or folder moves it to the **Trash**, and revealing a file uses **Show in Finder**.
- **Updates**: checking for updates opens the GitHub release page to download the new `.dmg` instead of replacing the app in place.
- **PDF export**: exporting to PDF requires Google Chrome, Microsoft Edge, or Chromium installed on your Mac.

## What's New

- **Switching between Edit and Read**: the line you are reading stays in place when switching between Edit and Read, and switching back before scrolling lands where you were in the earlier mode.
- **Colour emoji**: keycaps and symbols written as colour emoji now show in colour on the text line.
- **Image popover in Edit mode**: clicking an image in Edit mode opens only its own popover, without the selection toolbar covering its rows.
- **Case-only rename**: renaming a note or folder by changing letter case only now completes reliably.
- **Windows tray quit**: on Windows, choosing **Quit Marklore** from the system tray always ends the program.
- **Code block menu**: right-clicking the padding around a code block, including one inside a quote, opens the code block's menu, so you can insert a table there.
- **Pasting**: a link with an empty label keeps its destination, and text mixed with a table pastes into notes with Windows line endings (CRLF).
- **Exporting several notes or a folder**: the title added for each note no longer takes the anchor of one of its headings, so links to headings land on the right one.
- **Copying tables**: a table copied as rich text marks its header cells the way HTML export does.
- **Code blocks in lists**: a code block inside a list item no longer picks up the list's indentation in its code.
- **Windows updates**: updating downloads the smaller portable archive, checks it against the release's checksums, and stops if it is larger than 128 MiB; the automatic check runs at most once a day.

## Install on macOS (Apple Silicon, macOS 13 or newer)

1. Download `Marklore-v0.7.0-preview.3-macos-arm64.dmg`, open it, and drag **Marklore.app** to **Applications**.
2. Because this preview build has no Apple signature, macOS refuses the first start. After trying to open it once, open **System Settings → Privacy & Security**, scroll down to the Security section, and click **Open Anyway**.

Checksums are in `SHA256SUMS-v0.7.0-preview.3.txt`. Intel Macs are not included in this native build and can continue using the `0.6.x` (Electron) builds.

## Install or Update (Windows 10 / 11, x64)

- **From 0.7.0-preview.1 or 0.7.0-preview.2**: open `Settings → System & updates → Version` and click **Check for updates**. Your settings, tabs and drafts stay as they are.
- **New installation**: use the installer (`Marklore-Setup-v0.7.0-preview.3-x64.exe`) or the portable archive (`Marklore-v0.7.0-preview.3-win-x64-portable.zip`). Neither needs administrator rights.
- **From Marklore 0.6.8 (Electron)**: the first launch moves the old profile folder. Read [Profile Migration and Running 0.6.8 Alongside](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#profile-migration-and-running-068-alongside) first.

The build is not code-signed, so Windows SmartScreen may warn on first launch: choose **More info → Run anyway**. Checksums are in `SHA256SUMS-v0.7.0-preview.3.txt`.

The [known limits of 0.7.0-preview.1](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#known-limits-in-070-preview1) still apply.

---

# Marklore 0.7.0-preview.3 预览版发布说明

[English](#marklore-070-preview3-release-notes) · 简体中文

首个原生 macOS 预览版（Apple Silicon），另含编辑、粘贴、导出、复制表格和 Windows 更新方面的修复。

## 首个原生 macOS 预览版（Apple Silicon）

Marklore `0.7.0-preview.3` 首次提供适用于 **Apple Silicon（M1 及以上芯片）** 和 **macOS 13（Ventura）及更新系统**的原生构建。

这是一个早期预览版本：已在 GitHub 的 Mac 上完成编译与启动检查，但还没有经过充分的手动试用。

与 Windows 版相比，Mac 上的几处差异：

- **快捷键与菜单栏**：使用常见的 `⌘` 快捷键与 macOS 顶部菜单栏（`Marklore`、`文件`、`编辑`、`显示`、`窗口`、`帮助`）。
- **关闭窗口与退出**：关闭窗口后应用会留在**程序坞**中，点击程序坞图标可重新打开窗口；选择 **Marklore → 退出 Marklore**（`⌘Q`）才会完全退出程序。
- **访达与废纸篓**：删除笔记或文件夹会移到**废纸篓**，定位文件会**在访达中显示**。
- **检查更新**：检查更新后会打开 GitHub 发布页面供下载新版 `.dmg`，不会在应用内直接替换程序。
- **导出 PDF**：在 Mac 上导出 PDF 需要本机已安装 Google Chrome、Microsoft Edge 或 Chromium。

## 更新内容

- **编辑与阅读切换**：在编辑模式和阅读模式之间切换时，当前阅读行会保持在原来的位置；若在滚动页面前切换回去，也会回到此前所在的位置。
- **彩色表情符号**：数字键帽和指定为彩色表情的符号现在会在文本行上以彩色显示。
- **编辑模式下的图片浮层**：在编辑模式下点击图片只打开图片自己的浮层，选中工具栏不再遮挡它的操作行。
- **仅改大小写的重命名**：只改变笔记或文件夹名称字母大小写的重命名现在可以正常完成。
- **Windows 托盘退出**：在 Windows 上，从系统托盘退出程序时每次都会完全结束进程。
- **代码块菜单**：右键点击代码块（包括引用里的代码块）周围的空白处，会打开代码块的菜单，可以在那里插入表格。
- **粘贴**：标签为空的链接会保留链接地址；混有表格的文本可以粘贴进使用 Windows 换行（CRLF）的笔记。
- **导出多篇笔记或整个文件夹**：为每篇笔记添加的标题不再占用其中某个标题的锚点，指向标题的链接会跳到正确的位置。
- **复制表格**：以富文本复制表格时，表头单元格的标记方式与 HTML 导出一致。
- **列表中的代码块**：列表项里的代码块，代码内容不再带上列表的缩进。
- **Windows 更新**：更新时下载更小的便携压缩包，先按发布的校验值核对，超过 128 MiB 即停止；自动检查更新每天最多一次。

## 安装（macOS，Apple Silicon / macOS 13 及以上）

1. 下载 `Marklore-v0.7.0-preview.3-macos-arm64.dmg` 并打开，将 **Marklore.app** 拖入**应用程序**。
2. 由于该预览版没有 Apple 签名，首次打开会被系统拒绝。尝试打开一次后，打开**系统设置 → 隐私与安全性**，向下滚动到“安全性”一栏，点击**仍要打开**。

校验值见 `SHA256SUMS-v0.7.0-preview.3.txt`。暂未提供 Intel Mac 原生构建，Intel Mac 可继续使用 `0.6.x`（Electron）版本。

## 安装与更新（Windows 10 / 11，x64）

- **从 0.7.0-preview.1 或 0.7.0-preview.2 更新**：打开 `设置 → 系统与更新 → 版本`，点击**检查更新**。设置、标签和草稿保持不变。
- **全新安装**：使用安装包（`Marklore-Setup-v0.7.0-preview.3-x64.exe`）或便携压缩包（`Marklore-v0.7.0-preview.3-win-x64-portable.zip`），均无需管理员权限。
- **从 Marklore 0.6.8（Electron 版）升级**：首次启动会移动旧的配置目录，请先阅读[配置目录迁移与 0.6.8 并存说明](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#配置目录迁移与-068-并存说明)。

程序未做代码签名，首次启动时 Windows SmartScreen 可能提示，请选择**更多信息 → 仍要运行**。校验值见 `SHA256SUMS-v0.7.0-preview.3.txt`。

[0.7.0-preview.1 的已知限制](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#070-preview1-已知限制)仍然适用。
