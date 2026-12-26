# Distribution Build and Release Packaging

`Cargo.toml` keeps `[profile.gate]` unchanged for fast incremental test and swap builds, and adds `[profile.dist]` for public Windows builds. `.cargo/config.toml` sets `-C target-feature=+crt-static` for `x86_64-pc-windows-msvc` so the binary runs without a separate Visual C++ Redistributable.

## Profile choices (`[profile.dist]`)

- `inherits = "release"`, `debug = false`, `strip = "symbols"`, `lto = "fat"` (~49.28 MiB with static CRT).
- `panic` remains `unwind` (the `release` default) because vendored GPUI uses `std::panic::catch_unwind` around window message and text layout boundaries.

## Building and verifying path remapping

Run from the repository root on the Linux cross-build host (with `rust-env.sh` loaded):

```bash
bash scripts/build-dist.sh
```

Pass extra Cargo flags if needed, for example `--features shot` for scripted verification:

```bash
bash scripts/build-dist.sh --features shot
```

`scripts/build-dist.sh` applies `-C target-feature=+crt-static` plus `--remap-path-prefix` for the rustup toolchain/sysroot (`/rustc`), Cargo home (`/cargo`), and repository root (`/marklore`), outputs `target/x86_64-pc-windows-msvc/dist/marklore-gate.exe` and copies it to `Marklore.exe`, checks `strings` for remaining `/data/`, `/home/`, `$USER`, or `.cargo/registry` paths, verifies via `llvm-readobj --coff-imports` (or `objdump -p`) that no `VCRUNTIME*`, `MSVCP*`, `api-ms-win-crt-*`, or `ucrtbase` DLL is imported, and confirms the version in `Cargo.toml` is embedded in the version resource.

## Release workflow (GitHub Actions)

`.github/workflows/release.yml` runs the same scripts on a `windows-2022` runner. `build-dist.sh` then builds natively with `cargo build` (GPUI's shaders compiled by the SDK's `fxc.exe`) instead of `cargo xwin`, adds the Windows forms of the remapped paths and checks for them. Every dist build is `--locked` against the committed `Cargo.lock`. The toolchain is pinned to the one the Linux build host uses.

- Pushing a `v*` tag first checks that the tag is `v` + the version in `Cargo.toml` (the in-app updater looks for assets by that version) and that the tag has no release yet; publishing a draft pushes its tag, and that run stops there instead of building again. Then two jobs run side by side: the unit tests, and `package.sh`, `package-win.ps1`, `check-installer.ps1` and `smoke-install.ps1` (installs the setup silently, launches the installed and the portable app until their first frame, then uninstalls; see below). The assets are kept as a workflow artifact; only when both jobs pass do they get build provenance (`gh attestation verify <file> -R eigenfold/marklore`) and a **draft** release, which is reviewed and published by hand.
- Run it by hand (Actions → Release build → Run workflow) with an empty tag to get the assets as a workflow artifact only, or with a tag name to get a draft release whose tag is created when the draft is published.
- `.github/workflows/ci.yml` runs `scripts/check.sh` for every push to `main` and every pull request, the build checks on Windows, the script checks on Linux, and the crates without a window tested on Linux and type-checked for macOS, all at once; started by hand it also builds the test executables for `tests/e2e` and runs the window suites with them (`tests/e2e/ci.sh`). How its build cache stays current: `scripts/ci-file-times.pl`.
- `.github/workflows/audit.yml` runs `cargo audit --file Cargo.lock` every Monday (early UTC) and on manual dispatch, failing on security vulnerabilities while printing informational warnings without failing.

### Updating workflow action pins

All `.github/workflows/*.yml` files pin third-party `uses:` actions to 40-character commit SHAs followed by a `# vX.Y.Z` tag comment (and `audit.yml` pins `CARGO_AUDIT_VERSION`). When updating an action pin:

1. Resolve the target release tag with `gh api repos/<owner>/<repo>/git/ref/tags/<tag>`. If `.object.type` is `tag` (an annotated tag), dereference `.object.sha` with `gh api repos/<owner>/<repo>/git/tags/<sha>` to get the commit SHA.
2. Stay within the same major version unless you have reviewed breaking changes, update both the SHA and the `# vX.Y.Z` comment, and validate the edited YAML before committing.

## Two-step release packaging by hand

1. **Linux cross-build host** (builds `Marklore.exe`, generates `THIRD-PARTY-NOTICES.txt`, creates the portable zip, and writes initial checksums):

```bash
bash scripts/package.sh /path/to/dist-out
```

2. **Windows machine** (copies the Linux artifacts into `dist-out`, compiles `installer/marklore.nsi` with `makensis.exe /V4 /WX`, and updates `SHA256SUMS-v{version}.txt` for all assets):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-win.ps1 -OutDir <dist-out>
```

3. **Static verification** (checks `makensis /V4` log, guards on `DeleteRegKey`/`DeleteRegValue`, `$APPDATA` safety, zip contents, and SHA-256 checksums without running the installer):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\check-installer.ps1 -OutDir <dist-out>
```

4. **Install smoke test** (throwaway machine only: installs the setup silently into a per-run folder, checks its files, Start menu shortcut and HKCU uninstall entry, starts the installed and the unzipped portable `Marklore.exe` on a fixture note with a fresh `MARKLORE_DATA_DIR` until the log shows `startup first frame presented`, quits each with `--quit` and expects exit code 0, then runs the quiet uninstall and checks everything is gone, and last installs over stand-ins for the older versions; it refuses to run when any version of Marklore is already installed):

```powershell
pwsh -File scripts\smoke-install.ps1 -OutDir <dist-out>
```

## Release assets

- `Marklore-Setup-v{version}-x64.exe` — per-user NSIS installer (`%LOCALAPPDATA%\Programs\Marklore`). It removes older versions and keeps notes and settings: `installer/older-versions.nsh`.
- `Marklore-v{version}-win-x64-portable.zip` — portable archive (`Marklore.exe`, `marklore-mcp.exe`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`, `README.txt`; also what the in-app update downloads; distinct from Electron's `Marklore-v{version}-win-x64.zip`).
- `SHA256SUMS-v{version}.txt` — SHA-256 checksums covering the setup and portable zip.
