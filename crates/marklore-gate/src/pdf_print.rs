//! Print the standalone, CSP-restricted export document in a fresh Chromium profile.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use marklore_core::export::ExportError;
use marklore_core::i18n::t;

#[cfg(any(windows, unix, test))]
use {
    marklore_core::export::{MAX_EXPORT_BYTES, check_export_size},
    std::ffi::OsString,
    std::fs::{self, File},
    std::io::{self, Read},
};

#[cfg(unix)]
use crate::pdf_print_unix as unix;
#[cfg(windows)]
use crate::pdf_print_windows as windows;

#[cfg(any(target_os = "macos", all(unix, test)))]
fn find_chromium_in(roots: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    const CANDIDATES: &[&str] = &[
        "Google Chrome.app/Contents/MacOS/Google Chrome",
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "Chromium.app/Contents/MacOS/Chromium",
    ];
    for rel in CANDIDATES {
        for root in roots {
            let path = root.join(rel);
            if path.is_absolute()
                && path.is_file()
                && fs::metadata(&path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            {
                return Some(path);
            }
        }
    }
    None
}

pub(crate) fn find_chromium() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        for rel in [r"Google\Chrome\Application\chrome.exe", r"Microsoft\Edge\Application\msedge.exe"] {
            for root in ["ProgramFiles(x86)", "ProgramW6432", "ProgramFiles", "LOCALAPPDATA"] {
                if let Some(root) = std::env::var_os(root) {
                    let path = PathBuf::from(root).join(rel);
                    if path.is_absolute() && path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME") {
            let home_apps = PathBuf::from(home).join("Applications");
            if home_apps.is_absolute() {
                roots.push(home_apps);
            }
        }
        find_chromium_in(&roots)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(windows, unix, test))]
struct PrintDir(PathBuf);

#[cfg(any(windows, unix, test))]
impl PrintDir {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "marklore-pdf-{}",
            marklore_core::imginsert::generate_uuid_v4(),
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        // Windows inherits the current user's temporary directory ACL.
        #[cfg(not(unix))]
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

#[cfg(any(windows, unix, test))]
impl Drop for PrintDir {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            log::warn!("could not remove temporary PDF profile: {err}");
        }
    }
}

#[cfg(any(windows, unix, test))]
fn print_args(profile: &Path, input: &Path, output: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--headless=new",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-sync",
        "--disable-breakpad",
        "--disable-crash-reporter",
        "--no-pings",
        "--host-resolver-rules=MAP * ~NOTFOUND",
        "--proxy-server=http://127.0.0.1:9",
        "--proxy-bypass-list=<-loopback>",
        // Give Chromium's print task time to finish loading the embedded faces.
        "--virtual-time-budget=3000",
        "--no-pdf-header-footer",
        "--export-tagged-pdf",
        "--generate-pdf-document-outline",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(profile);
    let mut output_arg = OsString::from("--print-to-pdf=");
    output_arg.push(output);
    args.extend([profile_arg, output_arg, input.as_os_str().to_owned()]);
    args
}

#[cfg(any(windows, unix, test))]
fn read_pdf(path: &Path) -> Result<Vec<u8>, ExportError> {
    let file = File::open(path).map_err(print_error)?;
    let size = file.metadata().map_err(print_error)?.len();
    check_export_size(size)?;
    let mut bytes = Vec::new();
    file.take(MAX_EXPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(print_error)?;
    check_export_size(bytes.len() as u64)?;
    if !bytes.starts_with(b"%PDF-") || !bytes.trim_ascii_end().ends_with(b"%%EOF") {
        return Err(ExportError::new(t("无效的 PDF 导出结果")));
    }
    Ok(bytes)
}

#[cfg(any(windows, unix, test))]
pub(crate) fn print_error(err: io::Error) -> ExportError {
    ExportError::new(err.to_string())
}

pub(crate) fn timeout_ms_for_notes(note_count: usize) -> u32 {
    30_000u32
        .saturating_add((note_count as u32).saturating_mul(500))
        .min(120_000)
}

pub(super) fn print(chromium: &Path, html: &str, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, ExportError> {
    print_with_options(chromium, html, 30_000, cancel)
}

pub(super) fn print_with_options(
    chromium: &Path,
    html: &str,
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, ExportError> {
    #[cfg(any(windows, unix))]
    {
        let dir = PrintDir::new().map_err(print_error)?;
        let input = dir.0.join("document.html");
        let output = dir.0.join("document.pdf");
        fs::write(&input, html).map_err(print_error)?;
        let args = print_args(&dir.0.join("profile"), &input, &output);
        // Chromium handles document load and printing. The export document's
        // policy permits only embedded images and local or embedded fonts.
        #[cfg(windows)]
        windows::run_with_timeout(chromium, &dir.0, &args, timeout_ms, cancel)?;
        #[cfg(unix)]
        unix::run_with_timeout(chromium, &dir.0, &args, timeout_ms, cancel)?;
        read_pdf(&output)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (chromium, html, timeout_ms, cancel);
        Err(ExportError::new(t("找不到可用的 PDF 导出浏览器")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_command_uses_private_profile_and_keeps_sandbox_and_outline() {
        let args = print_args(
            Path::new("private temp/profile"),
            Path::new("private temp/document.html"),
            Path::new("private temp/document.pdf"),
        );
        for expected in [
            "--headless=new",
            "--no-first-run",
            "--disable-extensions",
            "--disable-background-networking",
            "--host-resolver-rules=MAP * ~NOTFOUND",
            "--virtual-time-budget=3000",
            "--user-data-dir=private temp/profile",
            "--no-pdf-header-footer",
            "--export-tagged-pdf",
            "--generate-pdf-document-outline",
            "--print-to-pdf=private temp/document.pdf",
        ] {
            assert!(args.iter().any(|arg| arg == expected), "{expected}");
        }
        assert_eq!(args.last().unwrap(), "private temp/document.html");
        assert!(!args.iter().any(|arg| arg == "--no-sandbox"));
    }

    #[test]
    fn print_dir_removes_document_and_profile_on_error() {
        let mut path = PathBuf::new();
        let mut export = || -> io::Result<()> {
            let dir = PrintDir::new()?;
            path = dir.0.clone();
            fs::create_dir(path.join("profile"))?;
            fs::write(path.join("profile/data"), "profile data")?;
            fs::write(path.join("document.html"), "document data")?;
            Err(io::Error::other("failed to print"))
        };
        assert!(export().is_err());
        assert!(!path.as_os_str().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn pdf_reader_rejects_oversize_and_incomplete_output() {
        let dir = PrintDir::new().unwrap();
        let output = dir.0.join("document.pdf");
        let file = File::create(&output).unwrap();
        file.set_len(MAX_EXPORT_BYTES as u64 + 1).unwrap();
        drop(file);
        assert_eq!(read_pdf(&output).unwrap_err().0, "导出结果过大（上限 96 MB）");
        fs::write(&output, b"%PDF-1.4\n").unwrap();
        assert!(read_pdf(&output).is_err());
        fs::write(&output, b"%PDF-1.4\n%%EOF\n").unwrap();
        assert!(read_pdf(&output).is_ok());
    }

    #[test]
    fn destination_refuses_to_overwrite_a_note_or_changed_file() {
        use marklore_core::export::ExportDestination;

        let dir = PrintDir::new().unwrap();
        let output = dir.0.join("document.pdf");
        fs::write(&output, b"original").unwrap();
        assert!(ExportDestination::capture(&output, &[output.clone()]).is_err());
        let snapshot = ExportDestination::capture(&output, &[]).unwrap();
        fs::write(&output, b"modified").unwrap();
        assert_eq!(snapshot.write(b"pdf").unwrap_err().0, "目标文件在导出期间改变，请另选文件名");
        assert_eq!(fs::read(&output).unwrap(), b"modified");

        ExportDestination::capture(&output, &[]).unwrap().write(b"pdf").unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"pdf");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn a_cancelled_html_export_of_one_note_writes_nothing() {
        use crate::export::{export_note_to_file, export_options_for};
        use crate::settings::Settings;

        let dir = PrintDir::new().unwrap();
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let cancel = AtomicBool::new(true);
        let new = dir.0.join("new.html");
        let err = export_note_to_file("# Note\n", &new, &opts, &[], Some(&cancel)).unwrap_err();
        assert!(err.is_cancelled());
        assert!(!new.exists());

        let there = dir.0.join("there.html");
        fs::write(&there, b"original").unwrap();
        let err = export_note_to_file("# Note\n", &there, &opts, &[], Some(&cancel)).unwrap_err();
        assert!(err.is_cancelled());
        assert_eq!(fs::read(&there).unwrap(), b"original");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);

        let going = AtomicBool::new(false);
        export_note_to_file("# Note\n", &there, &opts, &[], Some(&going)).unwrap();
        assert_ne!(fs::read(&there).unwrap(), b"original");
    }

    /// The browser hangs until it is stopped, so the export comes back early
    /// only if the cancel reaches it.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_pdf_export_of_one_note_stops_the_browser_and_writes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        use crate::export::{export_note_to_pdf, export_options_for};
        use crate::settings::Settings;

        let dir = PrintDir::new().unwrap();
        let started = dir.0.join("started");
        let browser = dir.0.join("hang-browser");
        fs::write(&browser, format!("#!/bin/sh\n: > \"{}\"\nsleep 60\n", started.display())).unwrap();
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();
        let dest = dir.0.join("note.pdf");
        fs::write(&dest, b"original").unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let (seen, flag) = (started.clone(), cancel.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline && !seen.exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            flag.store(true, Ordering::Relaxed);
        });
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let err = export_note_to_pdf(&browser, "# Note\n", &dest, &opts, &[], Some(&cancel)).unwrap_err();
        assert!(err.is_cancelled());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
    }

    #[cfg(unix)]
    #[test]
    fn macos_browser_search_prefers_chrome_edge_chromium_and_requires_exec() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PrintDir::new().unwrap();
        let sys_apps = dir.0.join("Applications");
        let user_apps = dir.0.join("UserApplications");
        let chrome = sys_apps.join("Google Chrome.app/Contents/MacOS/Google Chrome");
        let edge = user_apps.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge");
        let chromium = sys_apps.join("Chromium.app/Contents/MacOS/Chromium");

        for bin in [&chrome, &edge, &chromium] {
            fs::create_dir_all(bin.parent().unwrap()).unwrap();
            fs::write(bin, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(bin, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let roots = vec![sys_apps.clone(), user_apps.clone()];
        assert_eq!(find_chromium_in(&roots), None);

        fs::set_permissions(&chromium, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_chromium_in(&roots), Some(chromium));

        fs::set_permissions(&edge, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_chromium_in(&roots), Some(edge));

        fs::set_permissions(&chrome, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_chromium_in(&roots), Some(chrome));
    }

    #[cfg(unix)]
    #[test]
    fn unix_print_runs_private_profile_with_sandbox_and_reads_pdf() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PrintDir::new().unwrap();
        let args_log = dir.0.join("args.txt");
        let browser = dir.0.join("fake-browser");
        fs::write(
            &browser,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > "{}"
for a in "$@"; do
  case "$a" in
    --print-to-pdf=*)
      out="${{a#--print-to-pdf=}}"
      printf '%s\n%s\n' '%PDF-1.4' '%%EOF' > "$out"
      ;;
  esac
done
"#,
                args_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();

        let bytes = print_with_options(&browser, "<html><body>ok</body></html>", 5_000, None).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        let recorded: Vec<String> = fs::read_to_string(&args_log).unwrap().lines().map(str::to_string).collect();
        assert!(!recorded.iter().any(|a| a == "--no-sandbox"));
        assert!(recorded.iter().any(|a| a.starts_with("--user-data-dir=")));
    }

    #[cfg(unix)]
    #[test]
    #[expect(unsafe_code, reason = "asks `kill` whether the stopped processes are gone")]
    fn unix_print_timeout_and_cancel_kill_whole_process_group() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        fn alive(pid: i32) -> bool {
            const EPERM: i32 = 1;
            unsafe { kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(EPERM) }
        }
        fn wait_dead(pid: i32) -> bool {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !alive(pid) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            !alive(pid)
        }

        let dir = PrintDir::new().unwrap();
        let child_pid_file = dir.0.join("grandchild.pid");
        let browser = dir.0.join("hang-browser");
        fs::write(
            &browser,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
                child_pid_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();

        let err = unix::run_with_exact_timeout(&browser, &dir.0, &[], 400, None).unwrap_err();
        assert!(!err.is_cancelled());
        let gpid: i32 = fs::read_to_string(&child_pid_file).unwrap().trim().parse().unwrap();
        assert!(wait_dead(gpid), "grandchild {gpid} survived timeout");

        let _ = fs::remove_file(&child_pid_file);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        let pid_path = child_pid_file.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && !pid_path.exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel2.store(true, Ordering::Release);
        });
        let cerr = unix::run_with_exact_timeout(&browser, &dir.0, &[], 5_000, Some(&cancel)).unwrap_err();
        assert!(cerr.is_cancelled());
        let gpid2: i32 = fs::read_to_string(&child_pid_file).unwrap().trim().parse().unwrap();
        assert!(wait_dead(gpid2), "grandchild {gpid2} survived cancel");
    }
}
