//! Startup block / single-instance alert dialogs and `file://` open-URL decoding.

use std::path::{Path, PathBuf};

use marklore_core::i18n::t;

use super::portable::{RetryChoice, StartupBlock};
use super::resolve_handoff_paths;

#[cfg(all(windows, not(test)))]
fn show_startup_message_box(text: &str, retry_cancel: bool) -> RetryChoice {
    use std::ptr::null_mut;
    type Hwnd = isize;
    const MB_OK: u32 = 0x0000_0000;
    const MB_RETRYCANCEL: u32 = 0x0000_0005;
    const MB_ICONWARNING: u32 = 0x0000_0030;
    const IDRETRY: i32 = 4;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: Hwnd, lp_text: *const u16, lp_caption: *const u16, u_type: u32) -> i32;
    }

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let msg = wide(text);
    let title = wide("Marklore");
    let flags = MB_ICONWARNING | if retry_cancel { MB_RETRYCANCEL } else { MB_OK };
    // SAFETY: valid NUL-terminated UTF-16 strings passed to MessageBoxW.
    let res = unsafe { MessageBoxW(0, msg.as_ptr(), title.as_ptr(), flags) };
    let _ = null_mut::<u8>;
    if retry_cancel && res == IDRETRY {
        RetryChoice::Retry
    } else {
        RetryChoice::Exit
    }
}

#[cfg(any(target_os = "macos", test))]
const MACOS_ALERT_SCRIPT: &str = r#"on run argv
    set t to item 1 of argv
    set m to item 2 of argv
    try
        if (count of argv) is 4 then
            set bCancel to item 3 of argv
            set bRetry to item 4 of argv
            set r to display alert t message m as warning buttons {bCancel, bRetry} default button bRetry cancel button bCancel
            if button returned of r is bRetry then return "retry"
        else
            set bOk to item 3 of argv
            display alert t message m as warning buttons {bOk} default button bOk
        end if
    on error number -128
        return "exit"
    end try
    return "exit"
end run"#;

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_alert_args(text: &str, retry_cancel: bool) -> Vec<String> {
    let mut args = vec![
        "-e".to_string(),
        MACOS_ALERT_SCRIPT.to_string(),
        "Marklore".to_string(),
        text.to_string(),
    ];
    if retry_cancel {
        args.push(t("取消").into());
        args.push(t("重试").into());
    } else {
        args.push(t("确定").into());
    }
    args
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_alert_output(success: bool, stdout: &[u8], retry_cancel: bool) -> RetryChoice {
    if success && retry_cancel && String::from_utf8_lossy(stdout).trim() == "retry" {
        RetryChoice::Retry
    } else {
        RetryChoice::Exit
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn show_startup_message_box(text: &str, retry_cancel: bool) -> RetryChoice {
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(macos_alert_args(text, retry_cancel))
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Ok(out) if out.status.success() => parse_macos_alert_output(true, &out.stdout, retry_cancel),
        _ => {
            eprintln!("{text}");
            RetryChoice::Exit
        }
    }
}

#[cfg(not(any(all(windows, not(test)), all(target_os = "macos", not(test)))))]
fn show_startup_message_box(_text: &str, _retry_cancel: bool) -> RetryChoice {
    RetryChoice::Exit
}

pub(crate) fn prompt_startup_block(scripted: bool, block: &StartupBlock) -> RetryChoice {
    #[cfg(not(test))]
    marklore_core::i18n::set_lang(marklore_core::i18n::resolve_startup_lang("auto"));
    let (text, can_retry) = block.dialog_text();
    if scripted || cfg!(test) {
        eprintln!("{text}");
        return RetryChoice::Exit;
    }
    show_startup_message_box(&text, can_retry)
}

pub(crate) fn notify_already_running(scripted: bool) {
    #[cfg(not(test))]
    marklore_core::i18n::set_lang(marklore_core::i18n::resolve_startup_lang("auto"));
    if scripted || cfg!(test) {
        eprintln!("Marklore 已在运行"); // i18n-ignore
        return;
    }
    let _ = show_startup_message_box(t("Marklore 已在运行"), false);
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Decodes a `file://` URL (including percent-encoded UTF-8) into a path string
/// for [`resolve_handoff_paths`]. Non-`file://` schemes and non-local hosts are
/// rejected so callers can ignore and log them.
pub(crate) fn decode_file_url(url: &str) -> Result<String, &'static str> {
    let Some(prefix) = url.get(..7) else {
        return Err("unsupported scheme");
    };
    if !prefix.eq_ignore_ascii_case("file://") {
        return Err("unsupported scheme");
    }
    let rest = &url[7..];
    let path_with_qf = if rest.starts_with('/') {
        rest
    } else if rest
        .get(..10)
        .is_some_and(|h| h.eq_ignore_ascii_case("localhost/"))
    {
        &rest[9..]
    } else {
        return Err("unsupported file URL host");
    };
    let raw_path = path_with_qf.split(['?', '#']).next().unwrap_or(path_with_qf);
    let decoded = percent_decode_bytes(raw_path);
    Ok(String::from_utf8_lossy(&decoded).into_owned())
}

/// Resolves platform open-URL events (such as macOS Finder double-click or Dock
/// drop) through [`resolve_handoff_paths`], ignoring non-`file://` URLs.
pub(crate) fn resolve_open_urls(urls: &[String]) -> Vec<PathBuf> {
    let mut decoded = Vec::new();
    for url in urls {
        match decode_file_url(url) {
            Ok(path) => decoded.push(path),
            Err(reason) => {
                let scheme = url.split_once(':').map_or("<none>", |(s, _)| s);
                crate::log(&format!("open-urls: ignoring url ({reason}, scheme={scheme})"));
            }
        }
    }
    resolve_handoff_paths(Path::new("/"), &decoded)
}
