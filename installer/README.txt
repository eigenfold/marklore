Marklore Preview (Native Windows x64 Portable)

Running
- Double-click Marklore.exe to launch.
- Statically linked against the Windows CRT; no Visual C++ Redistributable is required.
- Unsigned preview build: Windows SmartScreen may show a prompt on first launch ("More info" -> "Run anyway").

Data storage
- By default, Marklore Preview stores app state in %APPDATA%\Marklore (never touches Electron's %APPDATA%\Marklore-Electron).
- To keep app state beside Marklore.exe instead, create a "data" folder next to Marklore.exe (or toggle Portable Mode in Settings).

Licenses
- See LICENSE and THIRD-PARTY-NOTICES.txt in this folder.

---

Marklore Preview（原生 Windows x64 便携版）

运行说明
- 双击 Marklore.exe 即可启动。
- 已静态链接 Windows 运行库，无需额外安装 VC++ Redistributable。
- 当前为未签名预览版，首次运行时 Windows SmartScreen 可能提示风险（可点击“更多信息” -> “仍要运行”）。

数据目录
- 默认将应用状态保存在 %APPDATA%\Marklore（不会读写 Electron 版的 %APPDATA%\Marklore-Electron）。
- 如需完全便携，可在 Marklore.exe 同级目录新建 data 文件夹，或在设置中开启便携模式。

开源许可
- 详见同目录下的 LICENSE 与 THIRD-PARTY-NOTICES.txt。
