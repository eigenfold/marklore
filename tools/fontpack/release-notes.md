# Marklore fonts `fonts-v1`

Downloadable reading, UI and code faces for Marklore. The apps fetch these files on first use, check each one against `fonts.json` / `SHA256SUMS`, and cache it locally. All files are unmodified upstream builds (full glyph set, no subsetting), renamed to stable file names. Every face is licensed under the SIL Open Font License 1.1; the licence texts are in `LICENSES/`.

| Face | Used for | File(s) | Size | Version | Source |
|---|---|---|---|---|---|
| Noto Sans SC | UI and sans-serif reading text, Chinese (黑体) | `NotoSansSC-VF.ttf` (variable, wght 100–900) | 17.8 MB | 2.004 | google/fonts `ofl/notosanssc` |
| Noto Serif SC | Serif reading text, Chinese (宋体) | `NotoSerifSC-VF.ttf` (variable, wght 200–900) | 25.1 MB | 2.003 | google/fonts `ofl/notoserifsc` |
| LXGW WenKai Screen | Kai reading face (楷体), with its own Latin | `LXGWWenKaiScreen-Regular.ttf` (400) | 26.1 MB | 1.530 | github.com/lxgw/LxgwWenKai-Screen release v1.530 |
| Literata | Latin serif reading text, paired with Noto Serif SC | `Literata-VF.ttf`, `Literata-Italic-VF.ttf` (variable, opsz 7–72, wght 200–900) | 0.96 + 0.90 MB | 3.103 | google/fonts `ofl/literata` |
| Maple Mono CN | Code; CJK glyphs at 2× Latin width | `MapleMonoCN-Regular.ttf`, `MapleMonoCN-Italic.ttf` (400) | 18.6 + 19.3 MB | 7.900 | github.com/subframe7536/maple-font release v7.9 (`MapleMono-CN.zip`) |

Total: 108.8 MB (108,768,414 bytes) for 7 font files.

Google Fonts files are taken from google/fonts commit `4662aa00aa3cbe69de11428b65ead922c2ab9683`. The exact upstream URL of each file, its SHA-256 and its licence file are listed in `fonts.json`.

Licences: all OFL-1.1, from the upstream `OFL.txt` (google/fonts directories, LxgwWenKai-Screen v1.530, maple-font v7.9; the Maple archive's `LICENSE.txt` is identical). Noto Sans SC reserves the font name "Source", and LXGW WenKai Screen reserves "霞鹜" / "落霞孤鹜" (and traditional forms) and "LXGW". These reservations only apply to modified versions; the files here are unmodified.

Not included: Maple Mono CN bold and other weights (static files, about 18.5 MB each, available upstream), and WOFF2 builds (no converter was available). Sarasa Mono SC (be5invis/Sarasa-Gothic v1.0.44, OFL-1.1) remains the documented alternative code face and is not part of this release.

---

# Marklore 字体包 `fonts-v1`

Marklore 按需下载的阅读、界面和代码字体。应用在第一次用到某个字体时下载对应文件，按 `fonts.json` / `SHA256SUMS` 校验后缓存到本地。所有文件都是上游原版构建（字符完整，没有子集化），只改成了固定的文件名。所有字体均采用 SIL Open Font License 1.1，许可证全文见 `LICENSES/`。

| 字体 | 用途 | 文件 | 大小 | 版本 | 来源 |
|---|---|---|---|---|---|
| Noto Sans SC（思源黑体） | 界面和无衬线阅读正文（黑体） | `NotoSansSC-VF.ttf`（可变字体，字重 100–900） | 17.8 MB | 2.004 | google/fonts `ofl/notosanssc` |
| Noto Serif SC（思源宋体） | 衬线阅读正文（宋体） | `NotoSerifSC-VF.ttf`（可变字体，字重 200–900） | 25.1 MB | 2.003 | google/fonts `ofl/notoserifsc` |
| LXGW WenKai Screen（霞鹜文楷屏幕阅读版） | 楷体阅读字体，自带西文 | `LXGWWenKaiScreen-Regular.ttf`（400） | 26.1 MB | 1.530 | github.com/lxgw/LxgwWenKai-Screen v1.530 |
| Literata | 西文衬线阅读字体，与思源宋体搭配 | `Literata-VF.ttf`、`Literata-Italic-VF.ttf`（可变字体，opsz 7–72，字重 200–900） | 0.96 + 0.90 MB | 3.103 | google/fonts `ofl/literata` |
| Maple Mono CN | 代码字体，中文正好是西文的 2 倍宽 | `MapleMonoCN-Regular.ttf`、`MapleMonoCN-Italic.ttf`（400） | 18.6 + 19.3 MB | 7.900 | github.com/subframe7536/maple-font v7.9（`MapleMono-CN.zip`） |

7 个字体文件合计 108.8 MB（108,768,414 字节）。

Google Fonts 的文件取自 google/fonts 提交 `4662aa00aa3cbe69de11428b65ead922c2ab9683`。每个文件的上游地址、SHA-256 和许可证文件见 `fonts.json`。

许可证：全部为 OFL-1.1，取自上游的 `OFL.txt`（google/fonts 各目录、LxgwWenKai-Screen v1.530、maple-font v7.9；Maple 压缩包里的 `LICENSE.txt` 与之相同）。Noto Sans SC 保留了字体名 "Source"，霞鹜文楷保留了 "霞鹜" / "落霞孤鹜"（含繁体写法）和 "LXGW"。这些保留名称只约束修改后的版本，本包中的文件均未修改。

未包含：Maple Mono CN 的粗体及其他字重（静态文件，每个约 18.5 MB，可从上游获取）；WOFF2 版本（本机没有转换工具）。更纱黑体等宽 Sarasa Mono SC（be5invis/Sarasa-Gothic v1.0.44，OFL-1.1）仍是备选代码字体，不在本次发布中。
