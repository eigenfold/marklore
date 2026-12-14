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

`scripts/build-dist.sh` applies `-C target-feature=+crt-static` plus `--remap-path-prefix` for the rustup toolchain/sysroot (`/rustc`), Cargo home (`/cargo`), and repository root (`/marklore`), outputs `target/x86_64-pc-windows-msvc/dist/marklore-gate.exe` and copies it to `Marklore.exe`, checks `strings` for remaining `/data/`, `/home/`, `$USER`, or `.cargo/registry` paths, verifies via `llvm-readobj --coff-imports` (or `objdump -p`) that no `VCRUNTIME*`, `MSVCP*`, `api-ms-win-crt-*`, or `ucrtbase` DLL is imported, and confirms `0.7.0-preview.1` is embedded in the version resource.

## Two-step release packaging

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

## Release assets

- `Marklore-v{version}-win-x64.exe` — standalone single-file binary (used by in-app self-update).
- `Marklore-Setup-v{version}-x64.exe` — per-user NSIS installer (`%LOCALAPPDATA%\Programs\Marklore Preview`, side by side with Electron).
- `Marklore-v{version}-win-x64-portable.zip` — portable archive (`Marklore.exe`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`, `README.txt`; distinct from Electron's `Marklore-v{version}-win-x64.zip`).
- `SHA256SUMS-v{version}.txt` — SHA-256 checksums covering the exe, setup, and portable zip.
