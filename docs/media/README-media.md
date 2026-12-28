# README Media Inventory

`README.zh-CN.md` uses the Chinese set, read in LXGW WenKai (`typeface kai`), and `README.md` the English set (`-en`), read in the default serif. Screenshots are 2x the window's logical size (2197x1249 for a `--size 1280x800` request, which the window fits to the screen); GIFs are the same frames scaled to 1600 px wide.

| Asset | Bytes | Pixels | Frames | Duration | Steps |
|---|---:|---|---:|---:|---|
| `logo.svg` | 1,296 | 88x88 (`viewBox="0 0 64 64"`) | 1 | – | vector layers and colours from `crates/marklore-gate/src/icons.rs` (`brand_logo`) and `theme.rs` (`brand_logo_colors`) |
| `download-windows.svg` | 750 | 216x56 | 1 | – | drawn by hand: download button in the brand colours, used by both READMEs |
| `download-macos.svg` | 806 | 216x56 | 1 | – | the same for macOS |
| `awesome-gpui.svg` | 807 | 176x28 | 1 | – | drawn by hand: badge for the Awesome GPUI list, which offers none itself |
| `main-window.png` | 681,078 | 2197x1249 | 1 | – | `steps/main-window.txt` |
| `main-window-en.png` | 687,875 | 2197x1249 | 1 | – | `steps/en/main-window.txt` |
| `reading-typography.png` | 477,496 | 2197x1249 | 1 | – | `steps/reading-typography.txt` |
| `reading-typography-en.png` | 407,310 | 2197x1249 | 1 | – | `steps/en/reading-typography.txt` |
| `overview-pair.png` | 656,357 | 2560x1040 | 1 | – | `steps/overview-pair.txt` + `steps/overview-pair-diagram.svg` |
| `overview-pair-en.png` | 638,149 | 2560x1040 | 1 | – | `steps/en/overview-pair.txt` + `steps/overview-pair-diagram-en.svg` |
| `ai-review.gif` | 495,834 | 1600x910 | 8 | 10.60 s | `steps/ai-review.txt` |
| `ai-review-en.gif` | 550,774 | 1600x910 | 8 | 10.60 s | `steps/en/ai-review.txt` |
| `browser-reading.gif` | 581,491 | 1600x910 | 6 | 8.30 s | `steps/browser-reading.txt` |
| `browser-reading-en.gif` | 442,274 | 1600x910 | 4 | 8.30 s | `steps/en/browser-reading.txt` (identical consecutive frames merged) |
| `equation-references.gif` | 893,590 | 1600x910 | 9 | 6.35 s | `steps/equation-references.txt` |
| `equation-references-en.gif` | 980,352 | 1600x910 | 9 | 6.35 s | `steps/en/equation-references.txt` |
| `wysiwyg-editing.gif` | 404,300 | 1600x910 | 7 | 9.20 s | `steps/wysiwyg-editing.txt` |
| `wysiwyg-editing-en.gif` | 399,807 | 1600x910 | 7 | 9.20 s | `steps/en/wysiwyg-editing.txt` |

Frame lists, delays and palette size for each GIF are in `steps/build-gifs.ps1`.

## Re-recording

Paths are relative to the repository root; `<scratch>` is any empty folder outside it.

1. Build the gate with `--features shot`.
2. Record each scene with `steps/record-scene.ps1`. It rebuilds the demo library (`prepare-library-zh.ps1` copies `assets/showcase/zh` to `<scratch>/zh/work/Marklore 示例`, `prepare-library-en.ps1` copies `assets/showcase/en` to `<scratch>/en/work/Marklore Showcase`, and both add the demo notes the scenes use), starts from an empty data folder (`MARKLORE_DATA_DIR`; `-Fonts` seeds `fonts/` with the optional faces, `LXGWWenKaiScreen-Regular.ttf` for the Chinese set and `NotoSerifSC-VF.ttf`), runs the build hidden at the display's own scale, and resamples every capture to 2x with high-quality bicubic:
   `powershell -NoProfile -File docs\media\steps\record-scene.ps1 -Gate <exe> -Lang zh -Scene ai-review -Scratch <scratch> -Fonts <fonts folder>`
   Scenes: `main-window`, `reading-typography`, `overview-pair`, `ai-review`, `browser-reading`, `equation-references`, `wysiwyg-editing`, each for `-Lang zh` and `-Lang en`.
3. Copy `<scratch>/<lang>/work/out/main-window.png` and `reading-typography.png` to `docs/media/` (with `-en` added for English).
4. Build the GIFs: `powershell -NoProfile -File docs\media\steps\build-gifs.ps1 -Lang zh -Scratch <scratch>`, then `-Lang en`.
5. Compose the overview pair from the SVG card and `<scratch>/<lang>/work/out/overview-space.png`:
   `$env:__COMPAT_LAYER = 'DPIUNAWARE'; powershell -NoProfile -STA -File docs\media\steps\compose-overview-pair.ps1 -Lang zh -SpacePng <scratch>\zh\work\out\overview-space.png`
