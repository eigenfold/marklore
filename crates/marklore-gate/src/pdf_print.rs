//! Print the standalone, CSP-restricted export document in a fresh Chromium profile.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use marklore_core::export::ExportError;
use marklore_core::i18n::t;

#[cfg(any(windows, test))]
use {
    marklore_core::export::{MAX_EXPORT_BYTES, check_export_size},
    std::ffi::OsString,
    std::fs::{self, File},
    std::io::{self, Read},
};

#[cfg(windows)]
#[path = "pdf_print_windows.rs"]
mod windows;

pub(crate) fn find_chromium() -> Option<PathBuf> {
    #[cfg(windows)]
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

#[cfg(any(windows, test))]
struct PrintDir(PathBuf);

#[cfg(any(windows, test))]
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

#[cfg(any(windows, test))]
impl Drop for PrintDir {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            log::warn!("could not remove temporary PDF profile: {err}");
        }
    }
}

#[cfg(any(windows, test))]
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

#[cfg(any(windows, test))]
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

#[cfg(any(windows, test))]
fn print_error(err: io::Error) -> ExportError {
    ExportError::new(err.to_string())
}

pub(crate) fn timeout_ms_for_notes(note_count: usize) -> u32 {
    30_000u32
        .saturating_add((note_count as u32).saturating_mul(500))
        .min(120_000)
}

pub(super) fn print(chromium: &Path, html: &str) -> Result<Vec<u8>, ExportError> {
    print_with_options(chromium, html, 30_000, None)
}

pub(super) fn print_with_options(
    chromium: &Path,
    html: &str,
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, ExportError> {
    #[cfg(windows)]
    {
        let dir = PrintDir::new().map_err(print_error)?;
        let input = dir.0.join("document.html");
        let output = dir.0.join("document.pdf");
        fs::write(&input, html).map_err(print_error)?;
        // Chromium handles document load and printing. The export document's
        // policy permits only embedded images and local or embedded fonts.
        windows::run_with_timeout(
            chromium,
            &dir.0,
            &print_args(&dir.0.join("profile"), &input, &output),
            timeout_ms,
            cancel,
        )?;
        read_pdf(&output)
    }
    #[cfg(not(windows))]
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
}
