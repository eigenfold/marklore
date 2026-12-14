# README Media Inventory

One line per asset in `docs/media/` with byte size, pixel dimensions, frame count, playback duration, and the step script (or source asset) used to produce it:

- `docs/media/logo.svg` — 1,296 B | 88x88 (`viewBox="0 0 64 64"`) | 1 frame (static SVG) | 0 ms | source: verbatim two-tone vector layers and colors (`#285e50`, `#f5f1e5`) from `crates/marklore-gate/src/icons.rs` (`brand_logo`) and `crates/marklore-gate/src/theme.rs` (`brand_logo_colors`)
- `docs/media/main-window.png` — 216,535 B | 1101x629 | 1 frame | 0 ms | steps: `docs/media/steps/main-window.txt`
- `docs/media/main-window-en.png` — 658,361 B | 2197x1249 (2x) | 1 frame | 0 ms | steps: `docs/media/steps/main-window-en.txt` (English showcase copied from `assets/showcase/en` to `<scratch>/work/Marklore Showcase`; the Fourier note's first section ends in a rule, so the rail bends into it; captured without DPIUNAWARE on a high-DPI display, then downscaled to 2x with high-quality bicubic)
- `docs/media/ai-review.gif` — 145,852 B | 680x388 | 8 frames | 10,600 ms (10.60 s, looping) | steps: `docs/media/steps/ai-review.txt` (`delaysMs`: `1200,1000,1400,1100,1600,1300,1500,1500`; `maxWidth`: `680`; `colors`: `128`)
- `docs/media/overview-pair.png` — 291,840 B | 1280x520 | 1 frame | 0 ms | source + steps: `docs/media/steps/overview-pair-diagram.svg` (left 5-step time-loop schematic SVG + render-and-pair command) paired with `docs/media/steps/overview-pair.txt` (right space-loop window capture)
- `docs/media/reading-typography.png` — 238,864 B | 1101x629 | 1 frame | 0 ms | steps: `docs/media/steps/reading-typography.txt`
- `docs/media/browser-reading.gif` — 175,108 B | 680x388 | 6 frames | 8,300 ms (8.30 s, looping) | steps: `docs/media/steps/browser-reading.txt` (`delaysMs`: `1300,1300,1400,1500,1400,1400`; `maxWidth`: `680`; `colors`: `128`)
- `docs/media/equation-references.gif` — 288,792 B | 680x388 | 9 frames | 6,350 ms (6.35 s, looping) | steps: `docs/media/steps/equation-references.txt` (selected frames `f0000,f0001,f0002,f0004,f0006,f0010,f0020,f0023,f0026`; `delaysMs`: `1500,1200,1600,90,90,90,90,90,1600`; `maxWidth`: `680`; `colors`: `128`)
- `docs/media/wysiwyg-editing.gif` — 111,565 B | 680x388 | 7 frames | 9,200 ms (9.20 s, looping) | steps: `docs/media/steps/wysiwyg-editing.txt` (`delaysMs`: `1200,1200,1300,1200,1200,1300,1800`; `maxWidth`: `680`; `colors`: `128`)

## Re-recording

1. Copy `assets/showcase/zh` to `<scratch>/work/Marklore 示例` and add the synthetic demo notes under `02-理工与排版/` (`频谱估计与窗函数.md`, `双语谱分析与折叠.md`, `原位编辑与保真保存.md`, plus `长篇信号处理手册.md` if matching the `02-理工与排版/_目录.md` sidebar tree in `main-window.png`).
2. Point `MARKLORE_DATA_DIR` and `FOLIO_DATA_DIR` to an isolated `<scratch>/data` folder (with `fonts/` pre-seeded with `NotoSerifSC-VF.ttf`), and set `__COMPAT_LAYER=DPIUNAWARE` on high-DPI Windows hosts to render at `1.00x` scale.
3. Run a `--features shot` build hidden from `<scratch>/work`:
   `Start-Process marklore-gate.exe -WorkingDirectory "<scratch>\work" -ArgumentList @("--script", "docs\media\steps\<scene>.txt", "--size", "1280x800", "<scratch>\work\Marklore 示例") -WindowStyle Hidden -Wait`
4. Assemble GIF frame sequences with `scripts/make-gif.ps1` using the frame lists and `delaysMs` above.
5. Regenerate `docs/media/overview-pair.png` (`1280x520`) from `docs/media/steps/overview-pair-diagram.svg` (2x `900x1040` vector source for the left 5-step co-creation time-loop card) and `<scratch>/work/out/overview-space.png` (captured by `docs/media/steps/overview-pair.txt`) by setting `$env:OVERVIEW_SPACE_PNG = "<scratch>\work\out\overview-space.png"` and running the built-in `.NET` (`DPIUNAWARE` STA `WebBrowser` + `System.Drawing` 2x bicubic downsample) PowerShell command in the top XML comment of `docs/media/steps/overview-pair-diagram.svg` from the repository root.
