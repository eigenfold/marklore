# Marklore 0.7.0-preview.2 Release Notes

English · [简体中文](#marklore-070-preview2-预览版发布说明)

A small update to the native preview: you choose which tabs come back at startup, and three fixes.

## What's New

- **Restore tabs at startup**: a new setting under `Settings → System & updates`.
  - **Not when opening a file** (default): a window started by opening a file shows only that file, does not keep its tabs when it closes, and leaves the tabs you saved earlier alone. Closing it quits Marklore even if you keep it in the tray. The top bar marks it as a **Temporary window**: click the label to keep the window and bring your last tabs back. Starting from the Start menu or taskbar restores your last tabs as before.
  - **Always**: the behavior of 0.7.0-preview.1.
  - **Never**: start without your last tabs.

  Unsaved drafts always come back, whichever you choose.
- **Tab groups**: closing the last tab in the row of a tab group now moves to its neighbor in the same group instead of the next group.
- **Library paths**: a note opened through a Windows short path (such as `PROGRA~1`) is matched to its library again.
- **Notes with Windows line endings (CRLF)**: punctuation typed at the end of a line inside a paragraph, list, quote or fold no longer lands on a new line.

Release files are now built, installed, launched and uninstalled on GitHub's own Windows machines before they are published.

## Install or Update (Windows 10 / 11, x64)

- **From 0.7.0-preview.1**: open `Settings → System & updates → Version` and click **Check for updates**. Your settings, tabs and drafts stay as they are.
- **New installation**: use the installer (`Marklore-Setup-v0.7.0-preview.2-x64.exe`) or the portable archive (`Marklore-v0.7.0-preview.2-win-x64-portable.zip`). Neither needs administrator rights.
- **From Marklore 0.6.8 (Electron)**: the first launch moves the old profile folder. Read [Profile Migration and Running 0.6.8 Alongside](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#profile-migration-and-running-068-alongside) first.

The build is not code-signed, so Windows SmartScreen may warn on first launch: choose **More info → Run anyway**. Checksums are in `SHA256SUMS-v0.7.0-preview.2.txt`.

The [known limits of 0.7.0-preview.1](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#known-limits-in-070-preview1) still apply.

---

# Marklore 0.7.0-preview.2 预览版发布说明

[English](#marklore-070-preview2-release-notes) · 简体中文

原生预览版的一次小更新：可以选择启动时恢复哪些标签页，另有三处修复。

## 更新内容

- **启动时恢复标签页**：`设置 → 系统与更新` 中的新设置。
  - **直接打开文件时不恢复**（默认）：直接打开文件启动的窗口只显示这个文件，关闭后不保留标签，也不会改动之前保存的标签；即使设置了关闭窗口后留在托盘，关闭它也会直接退出。顶栏会标出**临时窗口**，点击它即可保留这个窗口并恢复上次的标签。从开始菜单或任务栏启动时，照常恢复上次的标签。
  - **始终恢复**：与 0.7.0-preview.1 相同。
  - **从不恢复**：启动时不恢复上次的标签。

  无论选哪一项，未保存的草稿都会恢复。
- **标签分组**：关闭分组中最右边的标签后，会切换到同组相邻的标签，不再跳到下一个分组。
- **笔记库路径**：通过 Windows 短路径（如 `PROGRA~1`）打开的笔记，能重新对应到所属的笔记库。
- **Windows 换行（CRLF）的笔记**：在段落、列表、引用或折叠块里的行尾输入标点，不再跑到下一行。

发布文件现在都在 GitHub 的 Windows 机器上编译，发布前先完成安装、启动和卸载检查。

## 安装与更新（Windows 10 / 11，x64）

- **从 0.7.0-preview.1 更新**：打开 `设置 → 系统与更新 → 版本`，点击**检查更新**。设置、标签和草稿保持不变。
- **全新安装**：使用安装包（`Marklore-Setup-v0.7.0-preview.2-x64.exe`）或便携压缩包（`Marklore-v0.7.0-preview.2-win-x64-portable.zip`），均无需管理员权限。
- **从 Marklore 0.6.8（Electron 版）升级**：首次启动会移动旧的配置目录，请先阅读[配置目录迁移与 0.6.8 并存说明](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#配置目录迁移与-068-并存说明)。

程序未做代码签名，首次启动时 Windows SmartScreen 可能提示，请选择**更多信息 → 仍要运行**。校验值见 `SHA256SUMS-v0.7.0-preview.2.txt`。

[0.7.0-preview.1 的已知限制](https://github.com/eigenfold/marklore/blob/main/docs/release-notes-0.7.0-preview.1.md#070-preview1-已知限制)仍然适用。
