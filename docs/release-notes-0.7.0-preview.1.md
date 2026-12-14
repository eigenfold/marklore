# Marklore 0.7.0-preview.1 Release Notes

English · [简体中文](#marklore-070-preview1-预览版发布说明)

## What This Preview Is

Marklore `0.7.0-preview.1` is the first public preview of Marklore's native desktop rewrite. The entire application has been rebuilt in Rust on [`gpui-fast`](https://github.com/longbridge/gpui-fast) (Longbridge's high-performance GPUI branch), replacing the Electron and Chromium runtime with Direct3D 11 rendering, DirectWrite typography, RaTeX formula layout, a native full-text search index, and a built-in local MCP server.

- **Single native binary**: ships as a self-contained Windows x64 executable (statically linked against the Windows CRT — no separate Visual C++ Redistributable required). Warm startup reaches the first presented frame in about **150 ms**.
- **Preview quality**: `0.7.0-preview.1` covers the daily Marklore workflow — long-form reading, WYSIWYG editing in place, byte-preserving Markdown saves, links and backlinks, equation `\tag` references, single and multi-note HTML/PDF export, and AI marks and proposal review — verified against automated byte-round-trip and Electron-parity suites. It is released as a preview to gather real-world feedback across diverse Windows hardware, display scales, input methods (IME), and large libraries before `0.7.0` stable.
- **Your notes stay plain Markdown**: Marklore never modifies `.md` files unless you explicitly save (`Ctrl+S` or an accepted tree/AI action), writes untouched blocks back byte for byte, and keeps automatic backups before overwriting.

### What's New Beyond the Native Rewrite

- **Formula editing without page reflow**: clicking a formula opens a floating TeX popover by default while the rendered equation updates in place (`Settings → Edit → Formula editing` can also switch back to inline source editing). Display equations with `\tag{…}` align tags at the right margin, and `<a id="…"></a>` anchors on equations support clickable jumps, hover previews, outline entries with rendered math symbols, and backlink counts.
- **Pinned floating preview windows**: hover link previews, library search (`Ctrl+Shift+F`), and backlink lists all share one live peek card (`Space` or `Ctrl+P`). Click **Pin preview** to turn it into a movable, resizable floating reference window while you keep reading or editing.
- **Single and multi-note export**: export one note or batch-export a folder, subpage tree, or tab group to a bookmarked PDF, a standalone offline HTML file (keeping interactive `#` section folds and `<details>` blocks, with an optional **One note at a time** e-book view), or an HTML folder / `.zip` archive.
- **Refined Windows rendering and IME**: DirectWrite kerning alongside ligatures, Latin/CJK x-height alignment and automatic +100 weight compensation on Song serif faces, dark-mode window creation without a white startup flash, and full IME composition handling across the editor, formula popover, and search/filter inputs.

## How to Install (Windows 10 / 11, x64)

Before launching `0.7.0-preview.1` for the first time, **quit Marklore 0.6.8 completely** (including the system tray icon if background tray mode is enabled).

Neither download option requires administrator rights:

- **Per-user installer** (`Marklore-Setup-v0.7.0-preview.1-x64.exe`): installs into `%LOCALAPPDATA%\Programs\Marklore Preview` and registers **Marklore Preview** in the Start menu and Windows `Settings → Apps`, side by side with an existing Marklore 0.6.8 installation without overwriting its program folder.
- **Portable archive** (`Marklore-v0.7.0-preview.1-win-x64-portable.zip`): extract anywhere and run `Marklore.exe`. To keep all settings, session tabs, drafts, fonts, and backups completely isolated beside the executable (without touching `%APPDATA%`), create a `data` folder next to `Marklore.exe` before the first launch (or set `MARKLORE_DATA_DIR`). Turning on `Settings → System & updates → Portable mode` later moves the profile that the first launch already set up in `%APPDATA%` into `data`.
- *(Note: `Marklore-v0.7.0-preview.1-win-x64.exe` on the release page is the standalone raw executable used by in-app self-update.)*

Because preview builds are not code-signed, Windows SmartScreen may warn on first launch: choose **More info → Run anyway**. You can verify any download against `SHA256SUMS-v0.7.0-preview.1.txt`:

```powershell
Get-FileHash .\Marklore-Setup-v0.7.0-preview.1-x64.exe -Algorithm SHA256
```

## Profile Migration and Running 0.6.8 Alongside

> **Important:** Installing (and first launching) the preview moves an existing Electron profile to `%APPDATA%\Marklore-Electron`, where Marklore 0.6.8 (Electron) does not look; to keep using 0.6.8 alongside, point it there or copy the profile back.

How data-folder selection and profile migration work on first run and later runs:

1. **Data-folder precedence**: if `MARKLORE_DATA_DIR` is set, Marklore uses that folder without touching `%APPDATA%`. Otherwise, on a non-installed copy (not under `Program Files` or `%LOCALAPPDATA%\Programs` and without `Uninstall Marklore.exe`), if a `data` folder exists next to `Marklore.exe` (without a `DISABLED` marker), Marklore uses `data`; otherwise, if `Marklore.exe`'s own folder already contains `marklore.data` or `marklore-gate.*` files, it uses the program folder.
2. **First run and later runs on `%APPDATA%\Marklore`**: when none of the above overrides apply, Marklore checks `%APPDATA%\Marklore`. On **first launch** over an Electron profile (when `%APPDATA%\Marklore` lacks `marklore.data` and contains Electron entries such as `Local Storage` or `Preferences`, while `%APPDATA%\Marklore-Electron` does not yet exist), it renames `%APPDATA%\Marklore` to `%APPDATA%\Marklore-Electron` and creates a fresh `%APPDATA%\Marklore` marked with `marklore.data`. On **later runs**, because `marklore.data` is present, Marklore reuses `%APPDATA%\Marklore` directly. (If `%APPDATA%\Marklore` instead contains unrelated files from another app, an installed copy stops whereas a non-installed copy falls back to the program folder for that session.) Your Markdown note folders on disk are never moved or touched.
3. **Locks and conflicts**: if Marklore 0.6.8 is still running and holding file locks on `%APPDATA%\Marklore`, startup pauses and prompts you to close the Electron app and retry. If both an Electron `%APPDATA%\Marklore` and `%APPDATA%\Marklore-Electron` already exist, startup stops without modifying either folder so nothing is overwritten.
4. **Clean native profile**: `0.7.0-preview.1` starts with a fresh native profile (0.6.8 settings, open tabs, and AI marks stay intact inside `%APPDATA%\Marklore-Electron` and are not imported automatically on startup): use **Open folder** to re-add your library folders, and click **Connect** in `Settings → AI assistant` if you want Claude Code or Codex to use the preview's built-in MCP server.
5. **Running 0.6.8 alongside the preview** (so 0.6.8 reads its own data and the preview does not read it):
   - **Option A — preview on `%APPDATA%\Marklore`, 0.6.8 on `%APPDATA%\Marklore-Electron`**: launch Marklore 0.6.8 with `FOLIO_DATA_DIR=%APPDATA%\Marklore-Electron` scoped to that 0.6.8 shortcut or terminal (do not set `FOLIO_DATA_DIR` user-wide unless `MARKLORE_DATA_DIR` is also set, because the preview's headless MCP server falls back to `FOLIO_DATA_DIR` when `MARKLORE_DATA_DIR` is unset), while the preview uses `%APPDATA%\Marklore`; **or**
   - **Option B — 0.6.8 on `%APPDATA%\Marklore`, preview isolated**: run `0.7.0-preview.1` from the portable `.zip` with a `data` folder beside `Marklore.exe`—or launch the preview with `MARKLORE_DATA_DIR=%APPDATA%\Marklore-Preview`—and uninstall (or do not launch without `MARKLORE_DATA_DIR`) any installed **Marklore Preview** so the preview never reads or moves `%APPDATA%\Marklore`. If you already launched the preview once without portable `data` or `MARKLORE_DATA_DIR`, quit both versions, **remove or rename the native `%APPDATA%\Marklore` folder first** (for example, delete `%APPDATA%\Marklore` or move it to `%APPDATA%\Marklore-Preview` so `marklore.data` is no longer at `%APPDATA%\Marklore`), and then **copy `%APPDATA%\Marklore-Electron` back to `%APPDATA%\Marklore`** for 0.6.8 (keeping `%APPDATA%\Marklore-Electron` in place also prevents an accidental non-portable preview launch from moving `%APPDATA%\Marklore` again).

## How to Go Back to Marklore 0.6.8

Your Markdown files, `<a id="…"></a>` anchors, and `assets/` folders use the exact same plain-file format in both versions, so rolling back requires no file conversion:

1. Quit **Marklore Preview** completely (if tray mode is turned on, right-click the tray icon and choose **Quit Marklore**).
2. Remove or rename the native `%APPDATA%\Marklore` folder first (for example to `%APPDATA%\Marklore-Preview-backup`, removing `marklore.data` from `%APPDATA%\Marklore`), then move or copy `%APPDATA%\Marklore-Electron` back to `%APPDATA%\Marklore`.
3. Uninstall **Marklore Preview** from Windows `Settings → Apps` (or delete the portable folder) so a later preview launch cannot move `%APPDATA%\Marklore` again. Uninstalling automatically removes any Windows "Open with" or startup-at-sign-in entries pointing to Marklore Preview.
4. Open Marklore 0.6.8 (or re-install `Marklore-Setup-v0.6.8-x64.exe` from the [releases page](https://github.com/eigenfold/marklore/releases)). If you had connected Claude Code or Codex to Marklore Preview in `Settings → AI assistant`, click **Connect** once inside 0.6.8 to point them back.

## Known Limits in 0.7.0-preview.1

- **Platform support**: `0.7.0-preview.1` ships for **Windows 10 / 11 (x64)** only. No macOS build is included in this preview (experimental unsigned macOS `.dmg` builds remain on the **`0.6.x` (Electron) release line**); Linux is not planned.
- **Unsigned executable**: Windows SmartScreen prompts on first launch until code signing is added.
- **Clean native profile**: Electron settings, session tabs, and AI marks preserved in `%APPDATA%\Marklore-Electron` are not imported automatically on first launch.
- **Math syntax scope**: RaTeX supports KaTeX-compatible TeX math (`$…$`, `$$…$$`, `\(…\)`, `\[…\]`, `align`, `equation`, `gather`, `multline`, and `\tag{…}`), not a full TeX engine — arbitrary LaTeX packages, document-wide custom macros, and automatic `\label`/`\eqref` counter numbering without `\tag` are not supported.
- **Paths and scale caps**: direct UNC links (`\\server\share\…`) are not opened from notes (mapped drive letters such as SSHFS-Win and rclone drives work). Current limits by feature: **128 MB** per opened/edited note; **100** open (and session-restored) note tabs and **100** tab groups; **5,000 notes** and **20,000 folders** per library search, backlink, and link-rewrite walk (**up to 2 MB per indexed note**; up to **50** matching notes and **50** hits per note in search, and up to **200** excluded-folder entries); **20 images** per insertion batch (**32 MB** per inserted image, **64 MB** per batch; **64 MB** per displayed local image); **96 MB** output and **500** embedded images (**20 MB** per exported image) for single-file HTML or PDF export (up to **200 notes** when merging multiple notes into one HTML or PDF file); and **5,000 notes** (**1 GB** total output cap) for multi-note HTML folder / `.zip` export.
- **Benchmarks**: warm startup (~150 ms to first presented frame), typing latency, scroll frame time and memory are measured and listed in the README; display frame pacing on high-refresh screens (PresentMon) is still to be measured.

---

# Marklore 0.7.0-preview.1 预览版发布说明

[English](#marklore-070-preview1-release-notes) · 简体中文

## 关于本次预览版

Marklore `0.7.0-preview.1` 是原生重写版的首个公开预览。整个桌面应用已使用 Rust 基于 [`gpui-fast`](https://github.com/longbridge/gpui-fast)（Longbridge 的高性能 GPUI 分支）完整重写，以 Direct3D 11 渲染、DirectWrite 排版、RaTeX 公式布局、原生全文搜索索引和内置本地 MCP 服务器取代了原有的 Electron／Chromium 运行时。

- **单一原生可执行文件**：Windows x64 独立单文件主程序，已静态链接 Windows 运行库，无需另装 Visual C++ Redistributable。热启动至首帧呈现约 **150 ms**。
- **预览版定位**：`0.7.0-preview.1` 已覆盖日常核心闭环——长文阅读、原位所见即所得编辑、逐字节保真保存、双向链接与反向链接、公式 `\tag` 与锚点引用、单篇与多篇合并导出（HTML／PDF／ZIP），以及 AI 标记与提议逐处审阅——并通过了字节往返与 Electron 行为对齐自动化测试。发布预览版是为了在 `0.7.0` 正式版前，收集更多 Windows 硬件、高分屏缩放比例、中文输入法（IME）及大型笔记库下的实测反馈。
- **笔记始终是普通 Markdown 文件**：除非你显式保存（`Ctrl+S` 或确认改名／接受审阅），Marklore 不会写回 `.md` 文件；未改动的块逐字节原样保留，每次写入前都会留存备份。

### 原生重写之外的新改进

- **公式编辑不再引发页面重排**：默认采用浮动公式输入框（点击公式后在浮窗中编辑 TeX，页面上的公式原位实时更新，不会因展开源码而撑开段落；也可在 `设置 → 编辑 → 公式编辑方式` 中改回原位源码框）。独立公式的 `\tag{…}` 自动对齐正文右边缘；配合 `<a id="…"></a>` 锚点即可点击跳转、悬停预览、统计反向链接，并在目录中显示渲染后的数学符号。
- **可固定的悬浮预览窗**：链接悬停预览、全库搜索（`Ctrl+Shift+F`）和反向链接列表共用同一张实时预览卡片（`Space` 或 `Ctrl+P`）。点击卡片顶部的**固定预览**，即可将它变成可拖动、可调大小的独立悬浮参考窗，边对照边写作。
- **单篇与多篇合并导出**：既可导出当前笔记，也可从工具栏、文件夹树或标签分组批量导出多篇笔记，支持带书签的合并 PDF、保留 `#` 章节折叠与 `<details>` 交互折叠的单文件离线 HTML（可选**每次显示一篇**电子书翻页视图），以及带导航首页的 HTML 文件夹或 `.zip` 压缩包。
- **Windows 渲染与输入法细节调校**：DirectWrite 默认启用字距调整（kerning）与连字、中西文小写高度对齐、宋体自动 +100 字重补偿、深色模式下启动不再闪白屏，并在正文、公式浮窗及各处搜索筛选框中完整适配中文输入法预编辑（preedit）状态。

## 安装方式（Windows 10 / 11，x64）

首次启动 `0.7.0-preview.1` 前，**请先完全退出 Marklore 0.6.8**（若开启了后台留驻托盘，请在系统托盘图标上右键退出）。

以下两种方式均无需管理员权限：

- **当前用户安装包**（`Marklore-Setup-v0.7.0-preview.1-x64.exe`）：默认安装到 `%LOCALAPPDATA%\Programs\Marklore Preview`，在开始菜单和 Windows `设置 → 应用` 中登记为 **Marklore Preview**，与现有的 Marklore 0.6.8 程序目录并存，不会覆盖旧版程序文件。
- **便携压缩包**（`Marklore-v0.7.0-preview.1-win-x64-portable.zip`）：解压到任意目录后运行 `Marklore.exe`。若希望把所有设置、会话标签、草稿、下载字体与备份完全隔离在程序旁边（不读写 `%APPDATA%`），须在首次启动前在 `Marklore.exe` 同级新建 `data` 文件夹（或设置 `MARKLORE_DATA_DIR`）。启动后再在 `设置 → 系统与更新 → 便携模式` 中开启，会把首次启动时已在 `%APPDATA%` 建好的配置移入 `data`。
- *（注：发布页上的 `Marklore-v0.7.0-preview.1-win-x64.exe` 为供应用内一键更新使用的单文件主程序。）*

预览版尚未进行代码签名，首次启动时 Windows SmartScreen 可能提示“未知发布者”，请选择**更多信息 → 仍要运行**。你也可以对照同页的 `SHA256SUMS-v0.7.0-preview.1.txt` 校验下载文件：

```powershell
Get-FileHash .\Marklore-Setup-v0.7.0-preview.1-x64.exe -Algorithm SHA256
```

## 配置目录迁移与 0.6.8 并存说明

> **重要提示：** 安装（并首次启动）预览版会把原有的 Electron 配置目录移至 `%APPDATA%\Marklore-Electron`，而 Marklore 0.6.8（Electron 版）默认不会去那里读取；若要同时继续使用 0.6.8，请将它指向该目录，或把配置目录复制回去。

首次启动与后续启动的数据目录选择及迁移行为如下：

1. **数据目录优先级**：若设置了环境变量 `MARKLORE_DATA_DIR`，Marklore 直接使用该目录而不读写 `%APPDATA%`。否则，在非安装版（不在 `Program Files` 或 `%LOCALAPPDATA%\Programs` 下，且同目录无 `Uninstall Marklore.exe`）中，若 `Marklore.exe` 同级存在未带 `DISABLED` 标记的 `data` 文件夹，则使用 `data`；否则若 `Marklore.exe` 所在目录本身已有 `marklore.data` 或 `marklore-gate.*` 数据文件，则使用程序所在文件夹。
2. **首次启动与后续启动对 `%APPDATA%\Marklore` 的处理**：未命中上述覆盖项时，Marklore 检查 `%APPDATA%\Marklore`。**首次启动**遇到旧版 Electron 配置（`%APPDATA%\Marklore` 中无 `marklore.data`、含有 `Local Storage` 或 `Preferences` 等 Electron 项，且 `%APPDATA%\Marklore-Electron` 尚不存在）时，会将 `%APPDATA%\Marklore` 重命名为 `%APPDATA%\Marklore-Electron`，并新建写入 `marklore.data` 标记的原生 `%APPDATA%\Marklore`。**后续启动**检测到 `marklore.data` 后直接复用 `%APPDATA%\Marklore`。（若 `%APPDATA%\Marklore` 中已有其他无关程序的文件，安装版会停止启动，非安装版则仅在当次运行回退使用程序所在文件夹。）磁盘上的 Markdown 笔记文件夹本身绝不会被移动或改动。
3. **文件占用与并存冲突保护**：若 Marklore 0.6.8 仍在后台运行并占用 `%APPDATA%\Marklore`，启动会暂停并提示先关闭旧版再重试；若含 Electron 数据的 `%APPDATA%\Marklore` 与 `%APPDATA%\Marklore-Electron` 同时存在，程序会停止启动且不改动任一文件夹，防止覆盖数据。
4. **全新的原生配置**：`0.7.0-preview.1` 使用干净的原生配置启动（0.6.8 的设置、已开标签与 AI 标记完好保留在 `%APPDATA%\Marklore-Electron` 中，首次启动不会自动导入）：启动后用**打开文件夹**重新加入笔记库即可；若需让 Claude Code 或 Codex 连接预览版内置 MCP 服务，请在 `设置 → AI 助手` 中重新点一次**连接**。
5. **如何与 0.6.8 并存使用**（让 0.6.8 读取自身旧配置、且预览版不读写它）：
   - **方案 A — 预览版用 `%APPDATA%\Marklore`，0.6.8 用 `%APPDATA%\Marklore-Electron`**：仅在启动 Marklore 0.6.8 的快捷方式或终端中设置 `FOLIO_DATA_DIR=%APPDATA%\Marklore-Electron`（勿在未设置 `MARKLORE_DATA_DIR` 时将 `FOLIO_DATA_DIR` 设为全局用户环境变量，因为预览版无界面 MCP 服务在未设 `MARKLORE_DATA_DIR` 时会回退读取 `FOLIO_DATA_DIR`），预览版继续使用 `%APPDATA%\Marklore`；**或者**
   - **方案 B — 0.6.8 用 `%APPDATA%\Marklore`，隔离预览版**：使用 `0.7.0-preview.1` 便携压缩包并在 `Marklore.exe` 旁新建 `data` 文件夹——或为预览版设置 `MARKLORE_DATA_DIR=%APPDATA%\Marklore-Preview`——并卸载（或切勿在不带 `MARKLORE_DATA_DIR` 的情况下启动）安装版 **Marklore Preview**，使预览版完全不读写或迁移 `%APPDATA%\Marklore`。若此前已在未开启便携 `data` 且未设 `MARKLORE_DATA_DIR` 的情况下启动过一次预览版，请先完全退出两个版本，**先删除或重命名原生的 `%APPDATA%\Marklore` 文件夹**（例如删除 `%APPDATA%\Marklore`，或将其移至 `%APPDATA%\Marklore-Preview`，确保 `%APPDATA%\Marklore` 下不再留有 `marklore.data`），再**将 `%APPDATA%\Marklore-Electron` 复制回 `%APPDATA%\Marklore`** 供 0.6.8 使用（保留 `%APPDATA%\Marklore-Electron` 还能防止误开非便携预览版时再次迁走 `%APPDATA%\Marklore`）。

## 如何退回 Marklore 0.6.8

两个版本读写的是完全相同的普通 `.md` 文件、`<a id="…"></a>` 锚点与 `assets/` 附件目录，退回旧版无需转换任何笔记：

1. 完全退出 **Marklore Preview**（若开启了关闭窗口留驻托盘，请在托盘图标上右键选择**退出 Marklore**）。
2. 先删除原生的 `%APPDATA%\Marklore` 文件夹（或将其改名为 `%APPDATA%\Marklore-Preview-backup`，移除其中的 `marklore.data`），再把 `%APPDATA%\Marklore-Electron` 移回或复制回 `%APPDATA%\Marklore`。
3. 在 Windows `设置 → 应用` 中卸载 **Marklore Preview**（便携版直接删除解压目录即可），以免后续误启动预览版再次迁移 `%APPDATA%\Marklore`。卸载会自动清理指向 Marklore Preview 的“打开方式”注册项与开机自启项。
4. 打开 Marklore 0.6.8（或从[发布页](https://github.com/eigenfold/marklore/releases)重新运行 `Marklore-Setup-v0.6.8-x64.exe`）。若此前在预览版的 `设置 → AI 助手` 中改连过 Claude Code 或 Codex，回到 0.6.8 的设置里点一次**连接**即可切回。

## 0.7.0-preview.1 已知限制

- **平台范围**：`0.7.0-preview.1` 仅提供 **Windows 10 / 11（x64）** 原生构建，不包含 macOS 安装包（未签名的实验性 macOS `.dmg` 构建位于 **`0.6.x`（Electron）发布线**）；暂不计划 Linux 版本。
- **未代码签名**：添加代码签名前，首次运行会出现 Windows SmartScreen 提示。
- **原生配置需重新开启笔记库**：保存在 `%APPDATA%\Marklore-Electron` 中的旧版设置、会话标签与 AI 标记暂不在首次启动时自动导入。
- **公式语法范围**：RaTeX 支持与 KaTeX 一致的常用 TeX 数学语法（`$…$`、`$$…$$`、`\(…\)`、`\[…\]`、`align`、`equation`、`gather`、`multline` 及 `\tag{…}`），并非完整 TeX 引擎，不支持任意 LaTeX 宏包、跨块全局自定义宏，或脱离 `\tag` 的 `\label`／`\eqref` 自动编号。
- **网络路径与容量上限**：不支持从笔记直接打开 `\\server\share\…` 形式的 UNC 网络路径（SSHFS-Win、rclone 等映射为本地盘符的目录可正常打开）。各项功能上限：单篇打开与编辑笔记最大 **128 MB**；最多同时打开（及会话恢复）**100** 个笔记标签与 **100** 个标签分组；全库搜索、反向链接与改名改链单次遍历最多 **5,000 篇笔记**、**20,000 个文件夹**（**单篇索引上限 2 MB**；搜索最多列出 **50** 篇笔记、单篇最多 **50** 处命中，排除搜索文件夹最多 **200** 项）；单次插入图片最多 **20 张**（单张插入 **32 MB**、单批总计 **64 MB**；本地图片显示单张上限 **64 MB**）；单文件 HTML 或 PDF 导出输出上限 **96 MB**、内嵌图片最多 **500 张**（单张导出图片 **20 MB**，多篇合并为单个 HTML 或 PDF 时最多 **200 篇笔记**）；多篇 HTML 文件夹／`.zip` 批量导出最多 **5,000 篇笔记**（总输出上限 **1 GB**）。
- **性能基准数据**：热启动（首帧呈现约 150 ms）、打字延迟、滚动帧耗时和内存占用已经实测，数字见 README；高刷新率屏幕上的实际出帧节奏（PresentMon）还没有测。
