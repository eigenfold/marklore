//! The files of a program update (the gate's `desktop_update.rs`; Electron's
//! `desktop/updater.mjs`): a checked download is put in place of the program,
//! and the folder it went through is cleared after the next start. Windows
//! lets a running program be renamed but not replaced, so the program moves
//! into that folder first and the new one takes its name; when that second
//! step fails the first is undone, so the program is never missing from its
//! path. No network here: the caller downloads and checks the bytes.
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::backups::sha256_hex;

const NEW: &str = "new.exe";
const PENDING: &str = "pending";

/// Expected GitHub release asset filenames for the native Windows build of
/// `version` (raw exe downloaded and installed as `Marklore.exe`, plus sums).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAssets {
    pub program: String,
    pub sums: String,
}

pub fn release_assets(version: &str) -> ReleaseAssets {
    let version = version.strip_prefix('v').unwrap_or(version);
    ReleaseAssets {
        program: format!("Marklore-v{version}-win-x64.exe"),
        sums: format!("SHA256SUMS-v{version}.txt"),
    }
}

/// After `install`: the version it put in place and whether the running
/// program is that file (the update landed).
#[derive(Debug, PartialEq, Eq)]
pub struct Settled {
    pub version: String,
    pub updated: bool,
}

/// Whether `dir` allows creating and removing a file (e.g. an in-place update),
/// leaving existing files untouched.
pub fn dir_writable(dir: &Path) -> bool {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let probe = dir.join(format!(
        ".marklore-update-probe-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Puts `program` (release `version`, already checked against its
/// published sum) in place of `exe`, through `dir` beside it. The program
/// that was running stays in `dir` until `settle` after the next start.
pub fn install(dir: &Path, exe: &Path, program: &[u8], version: &str) -> io::Result<()> {
    install_with(dir, exe, program, version, |from, to| fs::rename(from, to))
}

fn install_with(
    dir: &Path,
    exe: &Path,
    program: &[u8],
    version: &str,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    // An earlier update's folder: a program still running from it keeps it.
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir)?;
    let new = dir.join(NEW);
    let old = dir.join(format!("previous-{}.exe", std::process::id()));
    let mut stranded = false;
    let result = (|| {
        let mut out = fs::File::create(&new)?;
        out.write_all(program)?;
        out.sync_all()?;
        drop(out);
        fs::write(dir.join(PENDING), format!("{version}\n{}\n", sha256_hex(program)))?;
        rename(exe, &old)?;
        if let Err(error) = rename(&new, exe) {
            if let Err(back) = rename(&old, exe) {
                stranded = true;
                return Err(io::Error::new(back.kind(), format!("{error}; {back}: {}", old.display())));
            }
            return Err(error);
        }
        Ok(())
    })();
    // Nothing of a failed update stays behind, unless the program itself
    // could not go back (the error names where it is).
    if result.is_err() && !stranded {
        let _ = fs::remove_dir_all(dir);
    }
    result
}

/// At start: what the last `install` left, reported once, then `dir` is
/// removed (a program still running from it keeps it until a later start).
pub fn settle(dir: &Path, exe: &Path) -> Option<Settled> {
    dir.symlink_metadata().ok()?;
    let pending = fs::read_to_string(dir.join(PENDING)).ok();
    let _ = fs::remove_file(dir.join(PENDING));
    let settled = pending.and_then(|text| {
        let mut lines = text.lines();
        let (version, sum) = (lines.next()?, lines.next()?);
        let updated = fs::read(exe).is_ok_and(|bytes| sha256_hex(&bytes) == sum);
        Some(Settled { version: version.to_string(), updated })
    });
    let _ = fs::remove_dir_all(dir);
    settled
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let name = format!("selfupdate-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("app.exe"), b"old program").unwrap();
            Self(path)
        }
        fn exe(&self) -> PathBuf {
            self.0.join("app.exe")
        }
        fn dir(&self) -> PathBuf {
            self.0.join("app-update")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn install_swaps_and_the_next_start_reports_and_clears() {
        let f = Fixture::new();
        install(&f.dir(), &f.exe(), b"new program", "1.2.3").unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
        let kept = fs::read_dir(f.dir()).unwrap().filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with("previous-")).unwrap();
        assert_eq!(fs::read(kept.path()).unwrap(), b"old program");
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
        assert!(!f.dir().exists());
        assert_eq!(settle(&f.dir(), &f.exe()), None);
    }

    #[test]
    fn settle_says_when_another_program_is_running() {
        let f = Fixture::new();
        install(&f.dir(), &f.exe(), b"new program", "1.2.3").unwrap();
        fs::write(f.exe(), b"something else").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: false }));
        // A folder without a pending update (cut short) is cleared silently.
        fs::create_dir_all(f.dir()).unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!f.dir().exists());
    }

    #[test]
    fn a_failed_swap_puts_the_program_back() {
        let f = Fixture::new();
        // The new program cannot take the name: the running one goes back.
        let calls = std::cell::Cell::new(0);
        let second_fails = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 { Err(io::Error::other("in use")) } else { fs::rename(from, to) }
        };
        assert!(install_with(&f.dir(), &f.exe(), b"new program", "1.2.3", second_fails).is_err());
        assert_eq!(calls.get(), 3);
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
        assert!(!f.dir().exists());
        // The program missing from its path: nothing is moved, the folder goes.
        assert!(install(&f.dir(), &f.0.join("missing.exe"), b"new program", "1.2.3").is_err());
        assert!(!f.dir().exists());
        // Neither step can be undone: the error says where the program is.
        let only_first = |from: &Path, to: &Path| {
            if from == f.exe() { fs::rename(from, to) } else { Err(io::Error::other("in use")) }
        };
        let error = install_with(&f.dir(), &f.exe(), b"new program", "1.2.3", only_first).unwrap_err();
        assert!(error.to_string().contains("previous-"));
        assert!(f.dir().exists());
    }

    #[test]
    fn dir_writable_probes_without_leaving_files() {
        let f = Fixture::new();
        assert!(dir_writable(&f.0));
        let probes: Vec<_> = fs::read_dir(&f.0)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|n| n.starts_with(".marklore-update-probe-"))
            .collect();
        assert!(probes.is_empty(), "leftover probes: {probes:?}");
        assert!(!dir_writable(&f.0.join("missing-dir")));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            struct ModeGuard<'a>(&'a Path);
            impl Drop for ModeGuard<'_> {
                fn drop(&mut self) {
                    let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
                }
            }
            let ro = f.0.join("ro");
            fs::create_dir_all(&ro).unwrap();
            let _guard = ModeGuard(&ro);
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            assert!(!dir_writable(&ro));
        }
    }

    #[test]
    fn release_assets_match_native_exe_and_sums() {
        let plain = release_assets("0.7.0");
        assert_eq!(plain.program, "Marklore-v0.7.0-win-x64.exe");
        assert_eq!(plain.sums, "SHA256SUMS-v0.7.0.txt");
        assert!(!plain.program.contains("-gate-"));
        assert!(!plain.program.ends_with(".zip"));

        let pre = release_assets("0.7.0-preview.1");
        assert_eq!(pre.program, "Marklore-v0.7.0-preview.1-win-x64.exe");
        assert_eq!(pre.sums, "SHA256SUMS-v0.7.0-preview.1.txt");

        let with_v = release_assets("v0.7.0-preview.2");
        assert_eq!(with_v.program, "Marklore-v0.7.0-preview.2-win-x64.exe");
        assert_eq!(with_v.sums, "SHA256SUMS-v0.7.0-preview.2.txt");
    }

    #[test]
    fn install_and_settle_preserve_prerelease_version_for_marklore_exe() {
        let f = Fixture::new();
        let exe = f.0.join("Marklore.exe");
        fs::write(&exe, b"old program").unwrap();
        install(&f.dir(), &exe, b"new program", "0.7.0-preview.2").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new program");
        assert_eq!(
            settle(&f.dir(), &exe),
            Some(Settled { version: "0.7.0-preview.2".into(), updated: true })
        );
    }
}
