# Font Pack (`tools/fontpack`)

Reproducible builder and published manifest metadata for Marklore's on-demand UI, reading, and code font pack (Noto Sans SC, Noto Serif SC, LXGW WenKai Screen, Literata, and Maple Mono CN, all SIL Open Font License 1.1).

The built `.ttf` files, `fonts.json`, `SHA256SUMS`, `LICENSES/`, and `release-notes.md` form the **`fonts-v1`** GitHub release asset that Marklore fetches, SHA-256 verifies, and caches on demand (`crates/marklore-core/src/font_catalog.rs`). Only the scripts and text metadata (`fonts.json`, `SHA256SUMS`, `release-notes.md`, `LICENSES/*`) are tracked in git; the `.ttf` binaries live in the `fonts-v1` release and in an external `-Root` scratch folder during builds.

## Workflow (`download.ps1` → `build.ps1` → `fontinfo.ps1`)

Pass an external working directory via `-Root <work-dir>` (required, no default; do not point `-Root` inside the git checkout):

1. **`download.ps1 -Root <work-dir>`**: Downloads the pinned upstream `.ttf` files, `MapleMono-CN.zip`, and `OFL.txt` licence files into `<work-dir>\upstream\`. Extract `<work-dir>\upstream\MapleMonoCN\MapleMono-CN.zip` into `<work-dir>\upstream\MapleMonoCN\extracted\` before building.
2. **`build.ps1 -Root <work-dir>`**: Copies the seven faces and five `LICENSES/*.txt` files into `<work-dir>\release\`, dot-sources `fontinfo.ps1` to read OpenType tables and variation axes, and writes `<work-dir>\release\fonts.json` and `<work-dir>\release\SHA256SUMS`.
3. **`fontinfo.ps1`**: Pure PowerShell OpenType/TrueType table reader (`Read-FontInfo <path>`), dot-sourced by `build.ps1` and usable directly (`. .\tools\fontpack\fontinfo.ps1; Read-FontInfo <ttf>`) to inspect family names, weights, `fvar` axes, and `cmap` coverage on the built `<work-dir>\release\*.ttf` assets.
