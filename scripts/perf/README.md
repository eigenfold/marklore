# Stress Benchmark Scripts (T232 / T255)

Deterministic stress-test generator and process-tree benchmark runner for comparing **marklore-gate**, **Electron Marklore**, and **Quiet.md** beyond the single-note typing/scroll harness (`scripts/perf-bench.ps1`).

## Files

- `scripts/perf/gen-stress-library.ps1` — Pure PowerShell deterministic generator (fixed seed `20261209`, identical bytes every run). Creates ~1,000 notes across 61 nested folders (depth 1–4) with bilingual prose, headings, lists, GFM tables, fenced code blocks, inline and display math (`\tag`), wiki/relative inter-note links, and 8 reused image assets from `assets/` (`_assets/`), plus one ~3.0 MB note (`big-3mb.md`) at the library root. Writes a manifest JSON outside the library containing 30 diverse tab candidates and a `tree_sha256` digest.
- `scripts/perf/proc-sampler.ps1` — Process-tree sampler (root PID + all descendants via `Win32_Process` + `.NET Process`), CSV exporter, and Markdown summary formatter (`start / peak / end / delta` for private bytes, working set, cumulative CPU time, handle count, and process count).
- `scripts/perf-stress.ps1` — Main runner executing scenarios S1–S4 sequentially in one app session, outputting one CSV per scenario (`s1-open-library.csv`, `s2-open-tabs.csv`, `s3-big-note-scroll.csv`, `s4-idle.csv`) plus `summary.md` and `summary.json`.

## Scenarios

| ID | Workload | Gate `--script` steps |
| :--- | :--- | :--- |
| **S1** | Open the 1,000-note library and wait for index + backlinks to settle | `refresh off`, `library-idle`, `backlinks-wait`, `motion-idle`, `mem-stats s1-done` |
| **S2** | Open 20+ tabs (default 24: math-, image-, table-, code-, and link-heavy) | `refresh on`, 24× (`open-tab <rel>`, `wait 32`, `wait-images`), `tab-state`, `refresh off`, `motion-idle`, `mem-stats s2-done` |
| **S3** | Open the multi-MB note (`big-3mb.md`) and scroll to the end | `refresh on`, `open-tab big-3mb.md`, `wait 32`, `wait-images`, `scrollbar`, `key ctrl-end`, `wait 300`, `refresh off`, `motion-idle`, `scrollbar`, `state`, `mem-stats s3-done` |
| **S4** | Idle after S1–S3 (default 600 s; configurable via `-IdleSeconds`) | `sleep <IdleSeconds*1000>`, `mem-stats s4-done`, `close-window` |

## Data-Dir Isolation

These scripts never touch `%APPDATA%\Marklore`, `%APPDATA%\Marklore-Electron`, `Documents`, `OneDrive`, or the repository root:

- **marklore-gate:** Sets **both** `MARKLORE_DATA_DIR` (primary env var in `desktop_portable.rs`; non-MCP GUI mode ignores `FOLIO_DATA_DIR`) and `FOLIO_DATA_DIR` to `<OutDir>\data-gate`, copies the exe into an isolated run folder, runs hidden (`--script`, `-WindowStyle Hidden`), and removes its isolated data and run folders on exit.
- **Electron Marklore:** Sets `FOLIO_DATA_DIR` to `<OutDir>\data-electron` (`desktop/main.mjs` calls `app.setPath("userData", userData)`). Also generates `<OutDir>\electron-s2-session.json` matching Electron's `session.json` schema (`roots`, `active`, `tabs`) for optional session-restore S2 testing.
- **Quiet.md:** Sets `QUIET_MD_HOME` to `<OutDir>\data-quiet` and registers the generated library via `quiet.exe folders add <LibraryDir>`.

## Coordinator Command Lines (Full Run on a Quiet Machine)

### 1. marklore-gate (`--profile gate --features shot`)

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf-stress.ps1 `
  -App gate `
  -Exe .\target\x86_64-pc-windows-msvc\gate\marklore-gate.exe `
  -ScratchDir <scratch-dir> `
  -IdleSeconds 600 -SampleIntervalSec 1
```

### 2. Electron Marklore (interactive checkpoints on a quiet machine)

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf-stress.ps1 `
  -App electron `
  -Exe "<PATH_TO_MARKLORE_ELECTRON_EXE>" `
  -ScratchDir <scratch-dir> `
  -IdleSeconds 600 -SampleIntervalSec 1 -SkipGenerate -ManualCheckpoints
```

(If launching unpacked Electron from a checkout, also pass `-ElectronAppDir "<PATH_TO_FOLIO_NOTES>"`.)

### 3. Quiet.md 0.2.4 (interactive checkpoints on a quiet machine)

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf-stress.ps1 `
  -App quiet `
  -Exe "<PATH_TO_QUIET_MD_EXE>" `
  -QuietCli "<PATH_TO_QUIET_CLI_EXE>" `
  -ScratchDir <scratch-dir> `
  -IdleSeconds 600 -SampleIntervalSec 1 -SkipGenerate -ManualCheckpoints
```

Pass `-PrintCommandOnly` with any `-App` to print the exact isolated environment and launch command without starting any process.

## CSV Schema

Every scenario CSV (`s1-open-library.csv` … `s4-idle.csv`) uses UTF-8 LF with columns:

```text
timestamp_utc,elapsed_s,scenario,proc_count,private_bytes,working_set_bytes,cpu_seconds,handle_count
```

`cpu_seconds` tracks cumulative CPU time across the entire process tree (preserving CPU from transient child processes that exit mid-scenario so deltas never go negative).

## Comparability Notes

- Gate's `--script` build (`--features shot`) enables the tagged counting allocator (`memprof.rs`) and runs in a hidden window where `sleep` does not pump OS `WM_PAINT` redraws.
- For README publication, run all compared apps on the same quiet machine with `-IdleSeconds 600` and state any window-visibility or `--features shot` differences alongside the table.
