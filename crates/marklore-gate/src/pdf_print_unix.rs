use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use marklore_core::export::ExportError;
use marklore_core::i18n::{t, tf};

use crate::export::pdf_print::print_error;

const PRINT_TIMEOUT_MS: u32 = 30_000;
const POLL_INTERVAL_MS: u64 = 20;
const TERM_GRACE_MS: u64 = 200;
const DRAIN_TIMEOUT_MS: u64 = 2_000;

const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const ESRCH: i32 = 3;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn group_alive(pgid: i32) -> bool {
    // SAFETY: Caller verified `pgid > 1`, so `-pgid < -1` targets only that process group;
    // signal 0 sends no signal and takes no pointers.
    let rc = unsafe { kill(-pgid, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() != Some(ESRCH)
}

pub(super) fn run_with_timeout(
    exe: &Path,
    cwd: &Path,
    args: &[OsString],
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportError> {
    run_with_exact_timeout(exe, cwd, args, timeout_ms.max(PRINT_TIMEOUT_MS), cancel)
}

pub(super) fn run_with_exact_timeout(
    exe: &Path,
    cwd: &Path,
    args: &[OsString],
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportError> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);

    let mut child = cmd.spawn().map_err(print_error)?;
    let pgid = i32::try_from(child.id())
        .ok()
        .filter(|&id| id > 1)
        .ok_or_else(|| print_error(io::Error::other("invalid child pid")))?;

    let started = Instant::now();
    let mut reaped = false;
    let result = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break Err(ExportError::cancelled());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                reaped = true;
                if status.success() {
                    break Ok(());
                }
                break Err(ExportError::new(t("无效的 PDF 导出结果")));
            }
            Ok(None) => {}
            Err(err) => break Err(print_error(err)),
        }
        if started.elapsed().as_millis() >= timeout_ms as u128 {
            break Err(ExportError::new(tf!(
                "导出排版超过 {} 秒，请减少所选笔记后重试",
                (timeout_ms / 1000).max(1)
            )));
        }
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    };

    // Wait for the whole process group to release the profile before temp dir drops.
    let drained = drain_process_group(&mut child, pgid, reaped);
    result.and(drained.map_err(print_error))
}

fn drain_process_group(child: &mut Child, pgid: i32, already_reaped: bool) -> io::Result<()> {
    if already_reaped && !group_alive(pgid) {
        return Ok(());
    }

    // SAFETY: `pgid > 1` targets only the spawned child's process group (`process_group(0)`); takes no pointers.
    unsafe { kill(-pgid, SIGTERM) };
    let term_deadline = Instant::now() + Duration::from_millis(TERM_GRACE_MS);
    while Instant::now() < term_deadline {
        let _ = child.try_wait();
        if !group_alive(pgid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }

    // SAFETY: `pgid > 1` targets only the spawned child's process group (`process_group(0)`); takes no pointers.
    unsafe { kill(-pgid, SIGKILL) };
    let kill_deadline = Instant::now() + Duration::from_millis(DRAIN_TIMEOUT_MS);
    while Instant::now() < kill_deadline {
        let _ = child.try_wait();
        if !group_alive(pgid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
    let _ = child.try_wait();
    if !group_alive(pgid) {
        return Ok(());
    }
    Err(io::Error::other(t("无法关闭 PDF 排版进程")))
}
