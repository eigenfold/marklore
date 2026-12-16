# End-to-End Merge Verification (`tests/e2e`)

All merge-verification scripts, input fixtures, and goldens live here. All runtime outputs (logs, screenshots, temporary note copies, copied executables) are written outside the repository under `MARKLORE_E2E_OUT`.

## Configuration

Copy `tests/e2e/local.env.example` to `tests/e2e/local.env` (gitignored) or export the variables directly in your shell. Environment variables already set in the shell take precedence over `tests/e2e/local.env`.

| Variable | Required by | Purpose |
|---|---|---|
| `MARKLORE_E2E_OUT` | All suites (except `startup-time.sh` if `STARTUP_WORK` is set) | Scratch/output folder outside the repository |
| `MARKLORE_GATE_EXE` | `verify-all.sh`, `build-main.sh`, `bl-run.sh`, and default `EXE` for single suites | Path to the built `marklore-gate.exe` (`--features shot`) |
| `MARKLORE_PREV_EXE` | `parity-prev.sh`, `verify-all.sh` (A/B) | Path to the previous `gate.exe` (defaults to `$MARKLORE_E2E_OUT/prev.exe`) |
| `MARKLORE_ROUNDTRIP_EXE` | `build-main.sh` | Copy destination for `roundtrip-check.exe` (defaults to `$MARKLORE_E2E_OUT/roundtrip-check.exe`) |
| `MARKLORE_BUILD_HOST` | `build-main.sh`, `verify-all.sh`, `swap-after-verify.sh` | SSH host alias for remote cross-compilation |
| `MARKLORE_REMOTE_GIT` | `build-main.sh`, `verify-all.sh` | Git remote name pointing to the remote build clone |
| `MARKLORE_REMOTE_REPO` | `build-main.sh`, `verify-all.sh`, `swap-after-verify.sh` | Repository path on the remote build host |
| `MARKLORE_RUST_ENV` | `build-main.sh`, `verify-all.sh`, `swap-after-verify.sh` | Environment script sourced before `cargo` on the build host |
| `MARKLORE_OWNER_EXE_DIR` | `swap-after-verify.sh` | Existing folder holding the installed `marklore-gate.exe` to swap after a passing verify |
| `MARKLORE_FONTS_DIR` | Optional (`settings.sh` and layout-pinned suites) | Pre-seeded fonts folder (`verified.json` + `.ttf` faces) for pixel-exact settings goldens |
| `MARKLORE_SETTINGS_GOLDEN` | Optional (`settings.sh`) | Set of goldens under `fixtures/settings/` (default `golden`; `golden-ci` on GitHub runners) |

Every script isolates `MARKLORE_DATA_DIR` and `FOLIO_DATA_DIR` inside `$MARKLORE_E2E_OUT`, so the active user profile directory is never read or modified.

## Suites

- **`verify-all.sh`**: Full merge-verification pipeline in order:
  1. `scripts/arch-check.sh`
  2. `build-main.sh` (push `main` to `$MARKLORE_REMOTE_GIT`, build `roundtrip-check` and `marklore-gate --features shot`, run `marklore-core` and `marklore-gate --features shot` tests, copy exes)
  3. Remote `cargo xwin clippy ... -D clippy::disallowed_methods` error count
  4. `regress.sh`
  5. `parity.sh`
  6. `treeops-rich.sh`
  7. `settings.sh`
  8. `tabclick.sh`
  9. `bl-run.sh` (`picker`, `repair`, `remove`) compared against `fixtures/backlinks/expected/expected-*.md`
  10. Speed A/B (`prev` vs `gate` on `fixtures/perf/perf.md` with `sc-nr.txt`)
  11. `startup-time.sh` (`5 warm`)
- **`regress.sh [exe]`**: Runs 15 editing/formatting regression suites (`quote`, `code`, `cells`, `props`, `tables`, `math`, `nest`, `cells2`, `ctxfull`, `polish`, `details`, `marks`, `sort`, `popover`, `imgbar`) against expected `.md` files (Electron's, except `imgbar`, written for the native app; a suite folder's `*.png` files are copied next to its note), plus `links` MD5 checks.
- **`parity.sh [exe]`**: Runs all 56 `fixtures/parity/steps/s*.txt` scripts on `sample.md` in inline formula mode (`serif`) and compares byte-for-byte with `fixtures/parity/expected/*.md`.
- **`parity-prev.sh [exe]`**: Runs `parity.sh` against `MARKLORE_PREV_EXE`.
- **`treeops-rich.sh [exe]`**: Runs `rich-steps.txt` on a copy of `fixtures/treeops-rich/rich-template` and diffs the resulting library tree against `fixtures/treeops-rich/expected`.
- **`settings.sh [exe]`**: Captures 18 light/dark Settings page screenshots and compares byte-for-byte with `fixtures/settings/golden/*.png` (made at 2x scale on a large screen; `MARKLORE_SETTINGS_GOLDEN=golden-ci` picks the set made on GitHub runners, 984 x 720 at 1x). Requires `MARKLORE_FONTS_DIR` for pixel-exact matches on downloaded CJK/serif faces.
- **`tabclick.sh [exe]`**: Tests real-speed tab clicks with `MARKLORE_CHROME_MOTION` both `off` and `on`.
- **`bl-run.sh <picker|repair|remove> [note-arg]`**: Runs one backlinks script on a copy of `fixtures/backlinks/lib` and prints non-debug log lines.
- **`startup-time.sh [exe] [runs=5] [warm|cold]`**: Measures median and max first-frame presentation latency from `startup ...: N ms` log lines.
- **`swap-after-verify.sh <rev> <pid> <next-rev|->`**: Waits for `<pid>`, checks `verify-<rev>.log` for a clean pass, verifies the remote checkout is still at `<rev>`, builds a plain (non-`shot`) `marklore-gate.exe`, hot-swaps `$MARKLORE_OWNER_EXE_DIR/marklore-gate.exe` (`marklore-gate-old.exe` / `new.tmp`), and starts `verify-all.sh` for `<next-rev>` unless `-`.
- **`swap-smoke.sh [script]`**: Offline smoke test for `swap-after-verify.sh` using fake `ssh`/`scp` on `PATH` and a temporary owner folder.
- **`ci.sh`**: The window suites without a build host (`regress`, `parity`, `treeops-rich`, `settings`, `tabclick`, backlinks), one line per suite and an exit code; the `e2e` job of `.github/workflows/ci.yml` runs it with the `e2e-exes` executables and the `fonts-v1` fonts. `startup-time.sh` stays a local measure.

## Running a single suite

```bash
# Using tests/e2e/local.env:
bash tests/e2e/regress.sh
bash tests/e2e/parity.sh
bash tests/e2e/treeops-rich.sh
bash tests/e2e/settings.sh
bash tests/e2e/tabclick.sh
bash tests/e2e/bl-run.sh picker

# Or overriding the executable on the command line:
bash tests/e2e/regress.sh /path/to/gate.exe
```

## Verify and swap

1. `bash tests/e2e/verify-all.sh > <MARKLORE_E2E_OUT>/verify-<rev>.log 2>&1` (`<rev>`: the first 7 characters of the commit). Never edit this log by hand.
2. `bash tests/e2e/swap-after-verify.sh <rev> <pid> -`, where `<pid>` is the verify process, or any number that is not a running process (for example `999999`, never `0`) once it has ended.
3. Tell the user what changed in the new executable and where to look.

## Workplace-text check

Before committing changes under `tests/e2e`, verify no host names, remote paths, local drive paths, or user names remain:

```bash
grep -rnE 'co[d]ex-tmp|lx[n]0|ln[x]0|/[d]ata/|zl[i]333|[D]:\\|App[D]ata' tests/e2e
```

(Should print nothing.)
