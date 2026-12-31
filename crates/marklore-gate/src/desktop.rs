//! Desktop integration: single-instance transport and HKCU file
//! association (T14 part 1), matching Electron's `desktop/main.mjs`,
//! `desktop/integration.mjs`, and `build/installer.nsh`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

use marklore_core::i18n::{t, tf};

#[path = "desktop_handoff.rs"]
mod handoff;
pub use handoff::{Handoff, decode_handoff, encode_handoff, resolve_handoff, resolve_handoff_paths};
pub(crate) use handoff::QUIT_ARG;
use handoff::{decode_handoff_len, encode_handoff_args};
#[cfg(windows)]
use handoff::MAX_HANDOFF_BYTES;

#[cfg(windows)]
#[path = "desktop_tray.rs"]
mod tray;

#[path = "desktop_login.rs"]
mod login;
pub(crate) use login::{BACKGROUND_ARG, LoginStatus};

#[path = "desktop_portable.rs"]
mod portable;
#[cfg(test)]
pub(crate) use portable::{FOREIGN_APPDATA_NOTICE, RetryChoice, resolve_mcp_env_dir};
pub(crate) use portable::{
    DATA_DIR_ENV, DataDirInfo, DataSource, LEGACY_DATA_DIR_ENV, PortableStatus, documents_dir,
    exe_dir, info as data_dir_info, init as init_data, path as data_path,
};

#[path = "desktop_startup.rs"]
mod startup;
pub(crate) use startup::{notify_already_running, prompt_startup_block, resolve_open_urls};
#[cfg(test)]
use startup::{macos_alert_args, parse_macos_alert_output};

#[path = "desktop_update.rs"]
mod update;
pub(crate) use update::{RESTART_SCRIPT_ENV, UpdateStatus};

const PIPE_ENV: &str = "MARKLORE_SINGLE_INSTANCE_PIPE";

#[derive(Default)]
struct InboxInner {
    queue: VecDeque<Handoff>,
    quit_requested: bool,
    closed: bool,
    waker: Option<Waker>,
    quit_waker: Option<Waker>,
}

/// Async queue delivering argument lists from secondary launches to `Shell`.
#[derive(Clone, Default)]
pub struct HandoffInbox(Arc<Mutex<InboxInner>>);

impl HandoffInbox {
    pub fn push(&self, handoff: Handoff) {
        let mut s = self.0.lock().unwrap();
        if s.closed {
            return;
        }
        if handoff.quit {
            s.quit_requested = true;
            if let Some(w) = s.quit_waker.take() {
                w.wake();
            }
            return;
        }
        s.queue.push_back(handoff);
        if let Some(w) = s.waker.take() {
            w.wake();
        }
    }

    pub fn close(&self) {
        let mut s = self.0.lock().unwrap();
        s.closed = true;
        if let Some(w) = s.waker.take() {
            w.wake();
        }
        if let Some(w) = s.quit_waker.take() {
            w.wake();
        }
    }

    pub async fn next(&self) -> Option<Handoff> {
        std::future::poll_fn(|cx| {
            let mut s = self.0.lock().unwrap();
            if let Some(handoff) = s.queue.pop_front() {
                return Poll::Ready(Some(handoff));
            }
            if s.closed {
                return Poll::Ready(None);
            }
            s.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    pub async fn next_quit(&self) -> bool {
        std::future::poll_fn(|cx| {
            let mut s = self.0.lock().unwrap();
            if s.quit_requested {
                s.quit_requested = false;
                return Poll::Ready(true);
            }
            if s.closed {
                return Poll::Ready(false);
            }
            s.quit_waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

const PIPE_JOIN_TIMEOUT_MS: u64 = 2_000;
const PIPE_JOIN_POLL_MS: u64 = 10;

fn join_thread_bounded(handle: std::thread::JoinHandle<()>, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    let poll = std::time::Duration::from_millis(PIPE_JOIN_POLL_MS);
    while !handle.is_finished() {
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(poll.min(deadline - now));
    }
    let _ = handle.join();
    true
}

/// Keeps the primary-instance pipe listener alive until app shutdown.
pub struct SingleInstanceGuard {
    stop: Arc<AtomicBool>,
    inbox: HandoffInbox,
    wake_target: String,
    thread: Option<std::thread::JoinHandle<()>>,
    join_timeout: std::time::Duration,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.inbox.close();
        if !self.wake_target.is_empty() {
            wake_listener(&self.wake_target);
        }
        if let Some(handle) = self.thread.take()
            && !join_thread_bounded(handle, self.join_timeout)
        {
            crate::log("single-instance listener thread did not stop in time; continuing shutdown");
        }
        if !self.wake_target.is_empty() {
            cleanup_listener_target(&self.wake_target);
        }
    }
}

pub enum SingleInstance {
    Disabled,
    Contended,
    Primary(SingleInstanceGuard, HandoffInbox),
    Forwarded,
}

pub use marklore_core::data_dir::pipe_name_for_data_dir;

fn resolve_pipe_name_with(
    scripted: bool,
    env_pipe: Option<&std::ffi::OsStr>,
    data_dir: Option<&Path>,
) -> Option<String> {
    if let Some(custom) = env_pipe {
        let raw = custom.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.eq_ignore_ascii_case("auto") {
                return Some(pipe_name_for_data_dir(data_dir.unwrap_or_else(|| Path::new("."))));
            }
            let sanitized: String = trimmed
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if !sanitized.is_empty() {
                return Some(sanitized);
            }
        }
    }
    if scripted {
        return None;
    }
    Some(pipe_name_for_data_dir(data_dir.unwrap_or_else(|| Path::new("."))))
}

pub fn resolve_pipe_name(scripted: bool) -> Option<String> {
    resolve_pipe_name_with(
        scripted,
        std::env::var_os(PIPE_ENV).as_deref(),
        portable::active_root().as_deref(),
    )
}

pub fn should_show_on_second_instance(background: bool, paths: &[PathBuf]) -> bool {
    let paths = paths.iter().map(|p| (p.as_path(), p.is_dir()));
    handoff::should_show_on_second_instance(background, paths)
}

pub fn try_acquire_single_instance(scripted: bool, background: bool, paths: &[PathBuf]) -> SingleInstance {
    let Some(pipe_name) = resolve_pipe_name(scripted) else {
        return SingleInstance::Disabled;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    try_acquire_named(&pipe_name, &cwd, background, paths)
}

pub fn try_acquire_named(pipe_name: &str, cwd: &Path, background: bool, paths: &[PathBuf]) -> SingleInstance {
    platform_try_acquire(pipe_name, cwd, background, paths)
}

#[cfg(windows)]
mod win_pipe {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type Handle = isize;

    const INVALID_HANDLE_VALUE: Handle = -1;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const PIPE_TIMEOUT_MS: u32 = 2000;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut c_void,
        ) -> Handle;
        fn ConnectNamedPipe(h_named_pipe: Handle, lp_overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(h_named_pipe: Handle) -> i32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: Handle,
        ) -> Handle;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
        fn ReadFile(
            h_file: Handle,
            lp_buffer: *mut u8,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            h_file: Handle,
            lp_buffer: *const u8,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn FlushFileBuffers(h_file: Handle) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    }

    fn last_error() -> u32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
    }

    struct SendHandle(Handle);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    use marklore_core::data_dir::pipe_path;

    fn read_exact(h: Handle, buf: &mut [u8]) -> bool {
        let mut off = 0;
        while off < buf.len() {
            let mut got: u32 = 0;
            let want = (buf.len() - off).min(u32::MAX as usize) as u32;
            // SAFETY: `h` is an open synchronous pipe handle; `buf[off..]` has at least `want` writable bytes and `&mut got` is valid.
            let ok = unsafe { ReadFile(h, buf[off..].as_mut_ptr(), want, &mut got, null_mut()) };
            if ok == 0 || got == 0 {
                return false;
            }
            off += got as usize;
        }
        true
    }

    fn write_all(h: Handle, buf: &[u8]) -> bool {
        let mut off = 0;
        while off < buf.len() {
            let mut put: u32 = 0;
            let want = (buf.len() - off).min(u32::MAX as usize) as u32;
            // SAFETY: `h` is an open synchronous pipe handle; `buf[off..]` has at least `want` readable bytes and `&mut put` is valid.
            let ok = unsafe { WriteFile(h, buf[off..].as_ptr(), want, &mut put, null_mut()) };
            if ok == 0 || put == 0 {
                return false;
            }
            off += put as usize;
        }
        true
    }

    fn create_server_pipe(target: &str) -> Result<Handle, u32> {
        let w = wide(target);
        // SAFETY: `w` is NUL-terminated UTF-16 outliving the call; security attributes pointer is null.
        let h = unsafe {
            CreateNamedPipeW(
                w.as_ptr(), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 1,
                MAX_HANDOFF_BYTES as u32, MAX_HANDOFF_BYTES as u32, PIPE_TIMEOUT_MS, null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h == 0 { Err(last_error()) } else { Ok(h) }
    }

    fn send_to_existing(target: &str, frame: &[u8], wait_ack: bool) -> Result<(), u32> {
        let w = wide(target);
        for _ in 0..5 {
            // SAFETY: `w` is NUL-terminated UTF-16 outliving the call; security attributes pointer is null.
            let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, null(), OPEN_EXISTING, 0, 0) };
            if h != INVALID_HANDLE_VALUE && h != 0 {
                let wrote = write_all(h, frame);
                // SAFETY: `h` is an open pipe handle from `CreateFileW`.
                unsafe { FlushFileBuffers(h); }
                let acked = if wait_ack && wrote {
                    let mut ack = [0u8; 2];
                    read_exact(h, &mut ack) && &ack == b"OK"
                } else {
                    wrote
                };
                // SAFETY: `h` is an owned pipe handle, closed once before returning.
                unsafe { CloseHandle(h); }
                return if acked { Ok(()) } else { Err(0) };
            }
            let err = last_error();
            if err == ERROR_PIPE_BUSY {
                // SAFETY: `w` is NUL-terminated UTF-16 outliving the call.
                let waited = unsafe { WaitNamedPipeW(w.as_ptr(), PIPE_TIMEOUT_MS) };
                if waited != 0 {
                    continue;
                }
            }
            return Err(err);
        }
        Err(ERROR_PIPE_BUSY)
    }

    fn run_listener(pipe: SendHandle, stop: Arc<AtomicBool>, inbox: HandoffInbox) {
        let h = pipe.0;
        while !stop.load(Ordering::Acquire) {
            // SAFETY: `h` is the listener's open synchronous server pipe handle; overlapped pointer is null.
            let connected = unsafe { ConnectNamedPipe(h, null_mut()) } != 0 || last_error() == ERROR_PIPE_CONNECTED;
            if !connected {
                break;
            }
            if stop.load(Ordering::Acquire) {
                // SAFETY: `h` is the connected server pipe handle owned by this listener.
                unsafe { DisconnectNamedPipe(h); }
                break;
            }
            let mut len_buf = [0u8; 4];
            if read_exact(h, &mut len_buf) {
                if let Some(len) = decode_handoff_len(len_buf) {
                    let mut payload = vec![0u8; len];
                    if read_exact(h, &mut payload) {
                        let _ = write_all(h, b"OK");
                        // SAFETY: `h` is the connected server pipe handle owned by this listener.
                        unsafe { FlushFileBuffers(h); }
                        if let Some((cwd, raw_args)) = decode_handoff(&payload) {
                            inbox.push(resolve_handoff(&cwd, &raw_args));
                        }
                    }
                }
            }
            // SAFETY: `h` is the connected server pipe handle owned by this listener.
            unsafe { DisconnectNamedPipe(h); }
        }
        // SAFETY: `h` is uniquely owned by this listener thread and closed once on exit.
        unsafe { CloseHandle(h); }
    }

    pub fn try_acquire(pipe_name: &str, cwd: &Path, background: bool, paths: &[PathBuf]) -> SingleInstance {
        let target = pipe_path(pipe_name);
        let first_err = match create_server_pipe(&target) {
            Ok(h) => return start_primary(target, h),
            Err(err) => err,
        };
        if !matches!(first_err, ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY | ERROR_ALREADY_EXISTS) {
            return SingleInstance::Contended;
        }
        if should_show_on_second_instance(background, paths) {
            // SAFETY: `AllowSetForegroundWindow` takes only a process ID flag and no pointers.
            unsafe { AllowSetForegroundWindow(ASFW_ANY); }
        }
        let encoded = encode_handoff_args(background, paths);
        let frame = encode_handoff(cwd, &encoded);
        match send_to_existing(&target, &frame, true) {
            Ok(()) => SingleInstance::Forwarded,
            Err(ERROR_FILE_NOT_FOUND) => match create_server_pipe(&target) {
                Ok(h) => start_primary(target, h),
                Err(_) => SingleInstance::Contended,
            },
            Err(_) => SingleInstance::Contended,
        }
    }

    fn start_primary(target: String, h: Handle) -> SingleInstance {
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = HandoffInbox::default();
        let send_h = SendHandle(h);
        let thread_stop = stop.clone();
        let thread_inbox = inbox.clone();
        let thread = std::thread::Builder::new()
            .name("marklore-instance".into())
            .spawn(move || run_listener(send_h, thread_stop, thread_inbox))
            .ok();
        SingleInstance::Primary(
            SingleInstanceGuard {
                stop,
                inbox: inbox.clone(),
                wake_target: target,
                thread,
                join_timeout: std::time::Duration::from_millis(PIPE_JOIN_TIMEOUT_MS),
            },
            inbox,
        )
    }

    pub fn send_frame(pipe_name: &str, frame: &[u8]) -> bool {
        send_to_existing(&pipe_path(pipe_name), frame, true).is_ok()
    }

    pub fn wake_listener(target: &str) {
        let _ = send_to_existing(target, &[0u8; 4], false);
    }

    pub fn cleanup_listener_target(_target: &str) {}
}

#[cfg(unix)]
mod unix_pipe {
    use super::*;
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    /// A short name under the temp folder: a socket path holds at most 104
    /// bytes on macOS, whose per-user temp folder alone takes about 50.
    pub(super) fn socket_path(name: &str) -> PathBuf {
        let digest = marklore_core::backups::sha256_hex(name.as_bytes());
        std::env::temp_dir().join(format!("marklore-{}.sock", &digest[..24]))
    }

    fn send_to_existing(path: &Path, frame: &[u8], wait_ack: bool) -> std::io::Result<()> {
        let mut stream = UnixStream::connect(path)?;
        let timeout = Some(std::time::Duration::from_secs(2));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        stream.write_all(frame)?;
        stream.flush()?;
        if wait_ack {
            let mut ack = [0u8; 2];
            stream.read_exact(&mut ack)?;
            if &ack != b"OK" {
                return Err(std::io::Error::new(ErrorKind::InvalidData, "bad handoff ack"));
            }
        }
        Ok(())
    }

    fn run_listener(listener: UnixListener, stop: Arc<AtomicBool>, inbox: HandoffInbox) {
        for conn in listener.incoming() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut stream) = conn else { break };
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut len_buf = [0u8; 4];
            if stream.read_exact(&mut len_buf).is_err() {
                continue;
            }
            let Some(len) = decode_handoff_len(len_buf) else {
                continue;
            };
            let mut payload = vec![0u8; len];
            if stream.read_exact(&mut payload).is_err() {
                continue;
            }
            let _ = stream.write_all(b"OK");
            let _ = stream.flush();
            if let Some((cwd, raw_args)) = decode_handoff(&payload) {
                inbox.push(resolve_handoff(&cwd, &raw_args));
            }
        }
    }

    pub fn try_acquire(pipe_name: &str, cwd: &Path, background: bool, paths: &[PathBuf]) -> SingleInstance {
        let path = socket_path(pipe_name);
        match UnixListener::bind(&path) {
            Ok(listener) => start_primary(path, listener),
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                let encoded = encode_handoff_args(background, paths);
                let frame = encode_handoff(cwd, &encoded);
                match send_to_existing(&path, &frame, true) {
                    Ok(()) => SingleInstance::Forwarded,
                    Err(err)
                        if matches!(
                            err.kind(),
                            ErrorKind::ConnectionRefused | ErrorKind::NotFound
                        ) =>
                    {
                        let _ = std::fs::remove_file(&path);
                        match UnixListener::bind(&path) {
                            Ok(listener) => start_primary(path, listener),
                            Err(_) => SingleInstance::Contended,
                        }
                    }
                    Err(_) => SingleInstance::Contended,
                }
            }
            Err(_) => SingleInstance::Contended,
        }
    }

    fn start_primary(path: PathBuf, listener: UnixListener) -> SingleInstance {
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = HandoffInbox::default();
        let thread_stop = stop.clone();
        let thread_inbox = inbox.clone();
        let thread = std::thread::Builder::new()
            .name("marklore-instance".into())
            .spawn(move || run_listener(listener, thread_stop, thread_inbox))
            .ok();
        SingleInstance::Primary(
            SingleInstanceGuard {
                stop,
                inbox: inbox.clone(),
                wake_target: path.to_string_lossy().into_owned(),
                thread,
                join_timeout: std::time::Duration::from_millis(PIPE_JOIN_TIMEOUT_MS),
            },
            inbox,
        )
    }

    pub fn send_frame(pipe_name: &str, frame: &[u8]) -> bool {
        send_to_existing(&socket_path(pipe_name), frame, true).is_ok()
    }

    pub fn is_pipe_active(pipe_name: &str) -> bool {
        let path = socket_path(pipe_name);
        if !path.exists() {
            return false;
        }
        match UnixStream::connect(&path) {
            Ok(_) => true,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                false
            }
            Err(_) => true,
        }
    }

    pub fn wake_listener(target: &str) {
        let _ = send_to_existing(Path::new(target), &[0u8; 4], false);
    }

    pub fn cleanup_listener_target(target: &str) {
        let _ = std::fs::remove_file(target);
    }
}

#[cfg(windows)]
pub(crate) use marklore_core::data_dir::is_data_dir_pipe_active;
#[cfg(windows)]
use win_pipe::{
    cleanup_listener_target,
    send_frame as platform_send_frame, try_acquire as platform_try_acquire, wake_listener,
};
#[cfg(unix)]
use unix_pipe::{
    cleanup_listener_target, is_pipe_active as platform_is_pipe_active,
    send_frame as platform_send_frame, try_acquire as platform_try_acquire, wake_listener,
};

#[cfg(all(not(windows), not(unix)))]
fn platform_try_acquire(_pipe_name: &str, _cwd: &Path, _background: bool, _paths: &[PathBuf]) -> SingleInstance {
    SingleInstance::Disabled
}
#[cfg(all(not(windows), not(unix)))]
fn platform_send_frame(_pipe_name: &str, _frame: &[u8]) -> bool {
    false
}
#[cfg(all(not(windows), not(unix)))]
fn platform_is_pipe_active(_pipe_name: &str) -> bool {
    false
}
#[cfg(all(not(windows), not(unix)))]
fn wake_listener(_target: &str) {}
#[cfg(all(not(windows), not(unix)))]
fn cleanup_listener_target(_target: &str) {}

#[cfg(not(windows))]
pub(crate) fn is_data_dir_pipe_active(data_dir: &Path) -> bool {
    platform_is_pipe_active(&pipe_name_for_data_dir(data_dir))
}

pub fn send_quit_to_pipe(pipe_name: &str) -> bool {
    let frame = encode_handoff(Path::new(""), &[PathBuf::from(QUIT_ARG)]);
    platform_send_frame(pipe_name, &frame)
}

pub fn request_quit_running() -> bool {
    let env_pipe = std::env::var_os(PIPE_ENV);
    let Some(pipe_name) = (if env_pipe.is_some() {
        resolve_pipe_name_with(
            false,
            env_pipe.as_deref(),
            portable::existing_data_dir_readonly().as_deref(),
        )
    } else {
        portable::existing_data_dir_readonly().map(|dir| pipe_name_for_data_dir(&dir))
    }) else {
        return false;
    };
    send_quit_to_pipe(&pipe_name)
}

// ---- File association (HKCU Opt-In Registration, `desktop/integration.mjs`) ----

pub const APPLICATION_NAME: &str = "Marklore";
pub const PROG_ID: &str = "Marklore.Markdown";
pub const OTHER_PROG_ID: &str = "Marklore.Other";
pub const CLASSES: &str = r"HKCU\Software\Classes";
pub const CAPABILITIES_REL: &str = r"Software\Marklore\Capabilities";
pub const CAPABILITIES: &str = r"HKCU\Software\Marklore\Capabilities";
pub const REGISTERED_APPS: &str = r"HKCU\Software\RegisteredApplications";
pub const EXTENSIONS: [&str; 2] = [".md", ".markdown"];
pub const OTHER_EXTENSIONS: [&str; 2] = [".diff", ".patch"];
pub const LEGACY_NAME: &str = "Folio Notes";
pub const LEGACY_PROG_ID: &str = "FolioNotes.Markdown";
pub const LEGACY_KEY: &str = r"HKCU\Software\FolioNotes";
pub const APP_USER_MODEL_ID: &str = "io.marklore.desktop";
pub const JUMP_LIST_CATEGORY: &str = "最近打开"; // i18n-key
pub const JUMP_LIST_LIMIT: usize = 8;
const MARKDOWN_TYPE_DESC: &str = "Markdown 文档"; // i18n-key
const OTHER_TYPE_DESC: &str = "Diff / Patch 文件"; // i18n-key
const APP_DESCRIPTION: &str = "离线 Markdown 笔记阅读与编辑"; // i18n-key
const WIN11_MIN_BUILD: u32 = 22000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegValueKind {
    RegSz,
    RegNone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegOp {
    Set {
        key: String,
        name: Option<String>,
        kind: RegValueKind,
        data: String,
    },
    DeleteValue {
        key: String,
        name: String,
    },
    DeleteTree {
        key: String,
    },
    DeleteKeyIfEmpty {
        key: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpListItem {
    pub title: String,
    pub description: String,
    pub program: String,
    pub arguments: String,
    pub icon_path: String,
    pub icon_index: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OsOp {
    Reg(RegOp),
    NotifyAssocChanged,
    OpenExternalUri(String),
    LaunchOpenAs(PathBuf),
    SetJumpList {
        app_id: String,
        category: String,
        items: Vec<JumpListItem>,
    },
    ClearJumpList {
        app_id: String,
    },
}

pub fn build_jump_list_items(executable: &str, recent_paths: &[PathBuf]) -> Vec<JumpListItem> {
    let mut items = Vec::new();
    for p in recent_paths {
        if items.len() >= JUMP_LIST_LIMIT {
            break;
        }
        let plain = crate::appshell::plain_path(p);
        let path_str = plain.to_string_lossy().into_owned();
        if path_str.is_empty() {
            continue;
        }
        let title = path_str
            .rsplit(['\\', '/'])
            .find(|s| !s.is_empty())
            .unwrap_or(&path_str)
            .to_string();
        items.push(JumpListItem {
            title,
            description: path_str.clone(),
            program: executable.to_string(),
            arguments: format!("\"{path_str}\""),
            icon_path: executable.to_string(),
            icon_index: 0,
        });
    }
    items
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtDefault {
    pub extension: &'static str,
    pub other: bool,
    pub ours: bool,
    pub known: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssociationStatus {
    pub supported: bool,
    pub executable: String,
    pub registered: bool,
    pub registered_here: bool,
    pub defaults: Vec<ExtDefault>,
    pub startup: LoginStatus,
    pub portable: PortableStatus,
    pub portable_busy: bool,
    pub data_dir: DataDirInfo,
    pub tray_available: bool,
    pub update: UpdateStatus,
}

impl AssociationStatus {
    fn format_owner(item: &ExtDefault) -> String {
        let owner = if item.ours {
            "Marklore"
        } else if item.known {
            t("其他应用")
        } else {
            t("未读取到用户默认项")
        };
        tf!("{ext}：{owner}", ext => item.extension, owner => owner)
    }

    pub fn register_button_label(&self) -> &'static str {
        if self.registered { t("更新") } else { t("注册") }
    }

    pub fn markdown_summary(&self) -> String {
        if !self.supported {
            return t("仅 Windows 可用").to_string();
        }
        let reg_state = if self.registered {
            if self.registered_here {
                t("已注册")
            } else {
                t("注册指向其他版本")
            }
        } else {
            t("未注册")
        };
        let assoc: Vec<String> = self
            .defaults
            .iter()
            .filter(|d| !d.other)
            .map(Self::format_owner)
            .collect();
        if assoc.is_empty() {
            reg_state.to_string()
        } else {
            format!("{reg_state} · {}", assoc.join(t("；")))
        }
    }

    pub fn other_formats_summary(&self, enabled: bool) -> String {
        if !enabled {
            return t("打开 .diff / .patch（统一 diff），只读查看；不进笔记库").to_string();
        }
        if self.supported && self.registered {
            let assoc: Vec<String> = self
                .defaults
                .iter()
                .filter(|d| d.other)
                .map(Self::format_owner)
                .collect();
            if !assoc.is_empty() {
                return assoc.join(t("；"));
            }
        }
        t("已开启；可从“打开”、拖入或文件夹中打开").to_string()
    }
}

fn is_windows_abs_path(exe: &str) -> bool {
    let b = exe.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || exe.starts_with(r"\\")
}

pub fn validate_executable(executable: &str) -> Result<(), String> {
    if !is_windows_abs_path(executable) || executable.contains(['"', '\r', '\n']) {
        return Err(t("无效程序路径").to_string());
    }
    Ok(())
}

fn reg_set(key: String, name: Option<&str>, kind: RegValueKind, data: impl Into<String>) -> RegOp {
    RegOp::Set {
        key,
        name: name.map(str::to_string),
        kind,
        data: data.into(),
    }
}

pub fn registration_ops(executable: &str, other: bool) -> Result<Vec<RegOp>, String> {
    validate_executable(executable)?;
    let icon = format!("\"{executable}\",0");
    let cmd = format!("\"{executable}\" \"%1\"");
    let mut ops = vec![
        reg_set(format!(r"{CLASSES}\{PROG_ID}"), None, RegValueKind::RegSz, t(MARKDOWN_TYPE_DESC)),
        reg_set(format!(r"{CLASSES}\{PROG_ID}\DefaultIcon"), None, RegValueKind::RegSz, icon.clone()),
        reg_set(format!(r"{CLASSES}\{PROG_ID}\shell\open\command"), None, RegValueKind::RegSz, cmd.clone()),
        reg_set(CAPABILITIES.to_string(), Some("ApplicationName"), RegValueKind::RegSz, APPLICATION_NAME),
        reg_set(CAPABILITIES.to_string(), Some("ApplicationDescription"), RegValueKind::RegSz, t(APP_DESCRIPTION)),
    ];
    for ext in EXTENSIONS {
        ops.push(reg_set(format!(r"{CAPABILITIES}\FileAssociations"), Some(ext), RegValueKind::RegSz, PROG_ID));
    }
    for ext in EXTENSIONS {
        ops.push(reg_set(format!(r"{CLASSES}\{ext}\OpenWithProgids"), Some(PROG_ID), RegValueKind::RegNone, ""));
    }
    if other {
        ops.push(reg_set(format!(r"{CLASSES}\{OTHER_PROG_ID}"), None, RegValueKind::RegSz, t(OTHER_TYPE_DESC)));
        ops.push(reg_set(format!(r"{CLASSES}\{OTHER_PROG_ID}\DefaultIcon"), None, RegValueKind::RegSz, icon));
        ops.push(reg_set(format!(r"{CLASSES}\{OTHER_PROG_ID}\shell\open\command"), None, RegValueKind::RegSz, cmd));
        for ext in OTHER_EXTENSIONS {
            ops.push(reg_set(format!(r"{CAPABILITIES}\FileAssociations"), Some(ext), RegValueKind::RegSz, OTHER_PROG_ID));
        }
        for ext in OTHER_EXTENSIONS {
            ops.push(reg_set(format!(r"{CLASSES}\{ext}\OpenWithProgids"), Some(OTHER_PROG_ID), RegValueKind::RegNone, ""));
        }
    }
    ops.push(reg_set(REGISTERED_APPS.to_string(), Some(APPLICATION_NAME), RegValueKind::RegSz, CAPABILITIES_REL));
    Ok(ops)
}

pub fn other_unregister_ops() -> Vec<RegOp> {
    let mut ops = vec![RegOp::DeleteTree {
        key: format!(r"{CLASSES}\{OTHER_PROG_ID}"),
    }];
    for ext in OTHER_EXTENSIONS {
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CAPABILITIES}\FileAssociations"),
            name: ext.to_string(),
        });
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CLASSES}\{ext}\OpenWithProgids"),
            name: OTHER_PROG_ID.to_string(),
        });
    }
    ops
}

pub fn legacy_unregister_ops() -> Vec<RegOp> {
    let mut ops = vec![
        RegOp::DeleteTree {
            key: format!(r"{CLASSES}\{LEGACY_PROG_ID}"),
        },
        RegOp::DeleteTree {
            key: LEGACY_KEY.to_string(),
        },
        RegOp::DeleteValue {
            key: REGISTERED_APPS.to_string(),
            name: LEGACY_NAME.to_string(),
        },
    ];
    for ext in EXTENSIONS {
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CLASSES}\{ext}\OpenWithProgids"),
            name: LEGACY_PROG_ID.to_string(),
        });
    }
    ops
}

#[cfg(any(feature = "shot", test))]
pub fn unregister_ops() -> Vec<RegOp> {
    let mut ops = vec![
        RegOp::DeleteTree {
            key: format!(r"{CLASSES}\{PROG_ID}"),
        },
        RegOp::DeleteTree {
            key: CAPABILITIES.to_string(),
        },
        RegOp::DeleteKeyIfEmpty {
            key: r"HKCU\Software\Marklore".to_string(),
        },
        RegOp::DeleteValue {
            key: REGISTERED_APPS.to_string(),
            name: APPLICATION_NAME.to_string(),
        },
    ];
    for ext in EXTENSIONS {
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CLASSES}\{ext}\OpenWithProgids"),
            name: PROG_ID.to_string(),
        });
    }
    ops.push(RegOp::DeleteTree {
        key: format!(r"{CLASSES}\{OTHER_PROG_ID}"),
    });
    for ext in OTHER_EXTENSIONS {
        ops.push(RegOp::DeleteValue {
            key: format!(r"{CLASSES}\{ext}\OpenWithProgids"),
            name: OTHER_PROG_ID.to_string(),
        });
    }
    ops
}

pub trait DesktopOs {
    fn is_supported(&self) -> bool;
    fn windows_build(&self) -> u32;
    fn reg_set(&mut self, key: &str, name: Option<&str>, kind: RegValueKind, data: &str) -> Result<(), String>;
    fn reg_delete_value(&mut self, key: &str, name: &str);
    fn reg_delete_tree(&mut self, key: &str);
    fn reg_delete_key_if_empty(&mut self, key: &str);
    fn reg_query_sz(&self, key: &str, name: Option<&str>) -> Option<String>;
    fn startup_approval(&self) -> Option<u8> {
        None
    }
    fn notify_assoc_changed(&mut self);
    fn open_external_uri(&mut self, uri: &str) -> Result<(), String>;
    fn launch_open_as(&mut self, sample_path: &Path) -> Result<(), String>;
    fn set_jump_list(&mut self, app_id: &str, category: &str, items: &[JumpListItem]) -> Result<(), String>;
    fn clear_jump_list(&mut self, app_id: &str) -> Result<(), String>;
    #[cfg(any(feature = "shot", test))]
    fn format_log(&self) -> Vec<String> {
        Vec::new()
    }
}

pub struct RecordingOs {
    pub supported: bool,
    pub build: u32,
    pub hkcu: BTreeMap<String, BTreeMap<String, (RegValueKind, String)>>,
    pub ops: Vec<OsOp>,
    #[cfg(test)]
    startup_approval: Option<u8>,
}

impl Default for RecordingOs {
    fn default() -> Self {
        Self {
            supported: true,
            build: 22631,
            hkcu: BTreeMap::new(),
            ops: Vec::new(),
            #[cfg(test)]
            startup_approval: None,
        }
    }
}

impl RecordingOs {
    fn value_slot(name: Option<&str>) -> String {
        name.unwrap_or("").to_string()
    }

    #[cfg(any(feature = "shot", test))]
    fn format_reg_op(op: &RegOp) -> String {
        match op {
            RegOp::Set { key, name, kind, data } => {
                let target = match name {
                    Some(n) => format!("/v \"{n}\""),
                    None => "/ve".to_string(),
                };
                let kind_s = match kind {
                    RegValueKind::RegSz => "REG_SZ",
                    RegValueKind::RegNone => "REG_NONE",
                };
                format!("REG ADD \"{key}\" {target} /t {kind_s} /d \"{data}\" /f")
            }
            RegOp::DeleteValue { key, name } => {
                format!("REG DELETE \"{key}\" /v \"{name}\" /f")
            }
            RegOp::DeleteTree { key } => {
                format!("REG DELETE \"{key}\" /tree /f")
            }
            RegOp::DeleteKeyIfEmpty { key } => {
                format!("REG DELETE \"{key}\" /ifempty /f")
            }
        }
    }
}

impl DesktopOs for RecordingOs {
    fn is_supported(&self) -> bool {
        self.supported
    }

    fn windows_build(&self) -> u32 {
        self.build
    }

    fn reg_set(&mut self, key: &str, name: Option<&str>, kind: RegValueKind, data: &str) -> Result<(), String> {
        let op = reg_set(key.to_string(), name, kind, data);
        self.ops.push(OsOp::Reg(op));
        self.hkcu
            .entry(key.to_string())
            .or_default()
            .insert(Self::value_slot(name), (kind, data.to_string()));
        Ok(())
    }

    fn reg_delete_value(&mut self, key: &str, name: &str) {
        self.ops.push(OsOp::Reg(RegOp::DeleteValue {
            key: key.to_string(),
            name: name.to_string(),
        }));
        if let Some(vals) = self.hkcu.get_mut(key) {
            vals.remove(name);
            if vals.is_empty() {
                self.hkcu.remove(key);
            }
        }
    }

    fn reg_delete_tree(&mut self, key: &str) {
        self.ops.push(OsOp::Reg(RegOp::DeleteTree {
            key: key.to_string(),
        }));
        let prefix = format!(r"{key}\");
        let keys: Vec<String> = self
            .hkcu
            .keys()
            .filter(|k| *k == key || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in keys {
            self.hkcu.remove(&k);
        }
    }

    fn reg_delete_key_if_empty(&mut self, key: &str) {
        self.ops.push(OsOp::Reg(RegOp::DeleteKeyIfEmpty {
            key: key.to_string(),
        }));
        let prefix = format!(r"{key}\");
        let has_children = self.hkcu.keys().any(|k| k.starts_with(&prefix));
        if !has_children {
            if self.hkcu.get(key).is_some_and(BTreeMap::is_empty) {
                self.hkcu.remove(key);
            }
        }
    }

    fn reg_query_sz(&self, key: &str, name: Option<&str>) -> Option<String> {
        let vals = self.hkcu.get(key)?;
        let (kind, val) = vals.get(&Self::value_slot(name))?;
        (*kind == RegValueKind::RegSz).then(|| val.clone())
    }

    #[cfg(test)]
    fn startup_approval(&self) -> Option<u8> {
        self.startup_approval
    }

    fn notify_assoc_changed(&mut self) {
        self.ops.push(OsOp::NotifyAssocChanged);
    }

    fn open_external_uri(&mut self, uri: &str) -> Result<(), String> {
        let checked = validate_external_uri(uri)?;
        self.ops.push(OsOp::OpenExternalUri(checked.to_string()));
        Ok(())
    }

    fn launch_open_as(&mut self, sample_path: &Path) -> Result<(), String> {
        self.ops.push(OsOp::LaunchOpenAs(sample_path.to_path_buf()));
        Ok(())
    }

    fn set_jump_list(&mut self, app_id: &str, category: &str, items: &[JumpListItem]) -> Result<(), String> {
        self.ops.push(OsOp::SetJumpList {
            app_id: app_id.to_string(),
            category: category.to_string(),
            items: items.to_vec(),
        });
        Ok(())
    }

    fn clear_jump_list(&mut self, app_id: &str) -> Result<(), String> {
        self.ops.push(OsOp::ClearJumpList {
            app_id: app_id.to_string(),
        });
        Ok(())
    }

    #[cfg(any(feature = "shot", test))]
    fn format_log(&self) -> Vec<String> {
        self.ops
            .iter()
            .map(|op| match op {
                OsOp::Reg(r) => Self::format_reg_op(r),
                OsOp::NotifyAssocChanged => "SHChangeNotify SHCNE_ASSOCCHANGED".to_string(),
                OsOp::OpenExternalUri(uri) => format!("OPEN_URI {uri}"),
                OsOp::LaunchOpenAs(p) => {
                    format!("LAUNCH rundll32.exe shell32.dll,OpenAs_RunDLL {}", p.display())
                }
                OsOp::SetJumpList {
                    app_id,
                    category,
                    items,
                } => {
                    let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
                    format!(
                        "JUMPLIST SET app={app_id} category=\"{category}\" count={} items=[{}]",
                        items.len(),
                        titles.join(",")
                    )
                }
                OsOp::ClearJumpList { app_id } => format!("JUMPLIST CLEAR app={app_id}"),
            })
            .collect()
    }
}

#[cfg(not(windows))]
struct UnsupportedOs;

#[cfg(not(windows))]
impl DesktopOs for UnsupportedOs {
    fn is_supported(&self) -> bool {
        false
    }

    fn windows_build(&self) -> u32 {
        0
    }

    fn reg_set(&mut self, _key: &str, _name: Option<&str>, _kind: RegValueKind, _data: &str) -> Result<(), String> {
        Err(t("仅 Windows 支持文件关联").to_string())
    }

    fn reg_delete_value(&mut self, _key: &str, _name: &str) {}
    fn reg_delete_tree(&mut self, _key: &str) {}
    fn reg_delete_key_if_empty(&mut self, _key: &str) {}

    fn reg_query_sz(&self, _key: &str, _name: Option<&str>) -> Option<String> {
        None
    }

    fn notify_assoc_changed(&mut self) {}

    fn open_external_uri(&mut self, uri: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            update::open_uri_with_command(Path::new("/usr/bin/open"), uri)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = uri;
            Err(t("仅 Windows 支持默认应用设置").to_string())
        }
    }

    fn launch_open_as(&mut self, _sample_path: &Path) -> Result<(), String> {
        Err(t("仅 Windows 支持默认应用设置").to_string())
    }

    fn set_jump_list(&mut self, _app_id: &str, _category: &str, _items: &[JumpListItem]) -> Result<(), String> {
        Ok(())
    }

    fn clear_jump_list(&mut self, _app_id: &str) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(windows)]
mod win_os {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    type HKey = *mut c_void;
    const HKEY_CURRENT_USER: HKey = 0x8000_0001u32 as i32 as isize as HKey;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_WRITE: u32 = 0x0002_0006;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_NONE: u32 = 0;
    const REG_SZ: u32 = 1;
    const REG_BINARY: u32 = 3;
    const ERROR_SUCCESS: i32 = 0;
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;
    const SW_SHOWNORMAL: i32 = 1;

    #[repr(C)]
    struct OsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegCreateKeyExW(
            h_key: HKey,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *mut c_void,
            phk_result: *mut HKey,
            lpdw_disposition: *mut u32,
        ) -> i32;
        fn RegOpenKeyExW(
            h_key: HKey,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut HKey,
        ) -> i32;
        fn RegSetValueExW(
            h_key: HKey,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> i32;
        fn RegQueryValueExW(
            h_key: HKey,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegDeleteValueW(h_key: HKey, lp_value_name: *const u16) -> i32;
        fn RegDeleteTreeW(h_key: HKey, lp_sub_key: *const u16) -> i32;
        fn RegDeleteKeyW(h_key: HKey, lp_sub_key: *const u16) -> i32;
        fn RegCloseKey(h_key: HKey) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(w_event_id: i32, u_flags: u32, dw_item1: *const c_void, dw_item2: *const c_void);
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> *mut c_void;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(lp_version_information: *mut OsVersionInfoW) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hkcu_subkey(key: &str) -> Option<&str> {
        key.strip_prefix(r"HKCU\")
    }

    struct RegKey(HKey);
    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `RegKey` only wraps a non-null HKEY opened by `RegCreateKeyExW` or `RegOpenKeyExW`, closed once on drop.
            unsafe { RegCloseKey(self.0); }
        }
    }

    pub struct WinOs;

    impl DesktopOs for WinOs {
        fn is_supported(&self) -> bool {
            true
        }

        fn windows_build(&self) -> u32 {
            let mut info = OsVersionInfoW {
                dw_os_version_info_size: std::mem::size_of::<OsVersionInfoW>() as u32,
                dw_major_version: 0,
                dw_minor_version: 0,
                dw_build_number: 0,
                dw_platform_id: 0,
                sz_csd_version: [0; 128],
            };
            // SAFETY: `info` matches `OSVERSIONINFOW` with `dw_os_version_info_size` set to its exact byte size.
            let rc = unsafe { RtlGetVersion(&mut info) };
            if rc == 0 { info.dw_build_number } else { 0 }
        }

        fn reg_set(&mut self, key: &str, name: Option<&str>, kind: RegValueKind, data: &str) -> Result<(), String> {
            let sub = hkcu_subkey(key).ok_or_else(|| tf!("不支持的注册表根键：{key}", key => key))?;
            let w_sub = wide(sub);
            let mut hkey: HKey = null_mut();
            // SAFETY: `w_sub` is NUL-terminated UTF-16 outliving the call; optional pointers are null.
            let rc = unsafe {
                RegCreateKeyExW(HKEY_CURRENT_USER, w_sub.as_ptr(), 0, null(), 0, KEY_WRITE, null_mut(), &mut hkey, null_mut())
            };
            if rc != ERROR_SUCCESS {
                return Err(tf!("写入注册表键失败（{rc}）：{key}", rc => rc, key => key));
            }
            let hkey = RegKey(hkey);
            let w_name = name.map(wide);
            let name_ptr = w_name.as_ref().map_or(null(), |w| w.as_ptr());
            let w_data = matches!(kind, RegValueKind::RegSz).then(|| wide(data));
            let (reg_type, data_ptr, bytes) = match &w_data {
                Some(w) => (REG_SZ, w.as_ptr().cast::<u8>(), (w.len() * 2) as u32),
                None => (REG_NONE, null(), 0),
            };
            // SAFETY: `hkey.0` stays open; `name_ptr` is null or NUL-terminated UTF-16; `data_ptr` holds `bytes` bytes (or null with 0).
            let set_rc = unsafe { RegSetValueExW(hkey.0, name_ptr, 0, reg_type, data_ptr, bytes) };
            if set_rc != ERROR_SUCCESS {
                return Err(tf!("写入注册表值失败（{set_rc}）：{key}", set_rc => set_rc, key => key));
            }
            Ok(())
        }

        fn reg_delete_value(&mut self, key: &str, name: &str) {
            let Some(sub) = hkcu_subkey(key) else { return };
            let w_sub = wide(sub);
            let mut hkey: HKey = null_mut();
            // SAFETY: `w_sub` is NUL-terminated UTF-16 outliving the call; `&mut hkey` is valid.
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w_sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) } == ERROR_SUCCESS {
                let hkey = RegKey(hkey);
                let w_name = wide(name);
                // SAFETY: `hkey.0` stays open; `w_name` is NUL-terminated UTF-16 outliving the call.
                unsafe { RegDeleteValueW(hkey.0, w_name.as_ptr()); }
            }
        }

        fn reg_delete_tree(&mut self, key: &str) {
            let Some(sub) = hkcu_subkey(key) else { return };
            let w_sub = wide(sub);
            // SAFETY: `w_sub` is NUL-terminated UTF-16 outliving the call; `HKEY_CURRENT_USER` is a predefined root handle.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, w_sub.as_ptr()); }
        }

        fn reg_delete_key_if_empty(&mut self, key: &str) {
            let Some(sub) = hkcu_subkey(key) else { return };
            let w_sub = wide(sub);
            // SAFETY: `w_sub` is NUL-terminated UTF-16 outliving the call; `HKEY_CURRENT_USER` is a predefined root handle.
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, w_sub.as_ptr()); }
        }

        fn reg_query_sz(&self, key: &str, name: Option<&str>) -> Option<String> {
            let sub = hkcu_subkey(key)?;
            let w_sub = wide(sub);
            let mut hkey: HKey = null_mut();
            // SAFETY: `w_sub` is NUL-terminated UTF-16 outliving the call; `&mut hkey` is valid.
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w_sub.as_ptr(), 0, KEY_READ, &mut hkey) } != ERROR_SUCCESS {
                return None;
            }
            let hkey = RegKey(hkey);
            let w_name = name.map(wide);
            let name_ptr = w_name.as_ref().map_or(null(), |w| w.as_ptr());
            let mut kind: u32 = 0;
            let mut byte_len: u32 = 0;
            // SAFETY: `hkey.0` stays open; null data buffer queries required byte length for `name_ptr`.
            let rc1 = unsafe { RegQueryValueExW(hkey.0, name_ptr, null_mut(), &mut kind, null_mut(), &mut byte_len) };
            if rc1 != ERROR_SUCCESS || kind != REG_SZ || byte_len == 0 {
                return None;
            }
            let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
            let mut actual = (buf.len() * 2) as u32;
            // SAFETY: `hkey.0` stays open; `buf` holds `actual` writable bytes (`buf.len() * 2 >= byte_len`).
            let rc2 = unsafe { RegQueryValueExW(hkey.0, name_ptr, null_mut(), &mut kind, buf.as_mut_ptr().cast::<u8>(), &mut actual) };
            if rc2 != ERROR_SUCCESS {
                return None;
            }
            let words = (actual as usize) / 2;
            let slice = &buf[..words.min(buf.len())];
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            Some(String::from_utf16_lossy(&slice[..end]).trim().to_string())
        }

        fn startup_approval(&self) -> Option<u8> {
            let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
            let mut key = null_mut();
            // SAFETY: `sub` is NUL-terminated UTF-16 outliving the call; `&mut key` is valid.
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut key) } != ERROR_SUCCESS {
                return None;
            }
            let key = RegKey(key);
            let name = wide(APPLICATION_NAME);
            let mut kind = 0;
            let mut value = [0u8; 12];
            let mut len = value.len() as u32;
            // SAFETY: `key.0` stays open; `name` is NUL-terminated UTF-16; `value` holds `len` (12) writable bytes.
            let result = unsafe { RegQueryValueExW(key.0, name.as_ptr(), null_mut(), &mut kind, value.as_mut_ptr(), &mut len) };
            (result == ERROR_SUCCESS && kind == REG_BINARY && len > 0).then_some(value[0])
        }

        fn notify_assoc_changed(&mut self) {
            // SAFETY: `SHCNE_ASSOCCHANGED` with `SHCNF_IDLIST` takes null item pointers.
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, null(), null()); }
        }

        fn open_external_uri(&mut self, uri: &str) -> Result<(), String> {
            let checked = validate_external_uri(uri)?;
            let op = wide("open");
            let file = wide(checked);
            // SAFETY: `op` and `file` are NUL-terminated UTF-16 buffers outliving the call; optional pointers are null.
            let rc = unsafe { ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL) } as usize;
            if rc > 32 { Ok(()) } else { Err(tf!("打开系统设置失败（{rc}）", rc => rc)) }
        }

        fn launch_open_as(&mut self, sample_path: &Path) -> Result<(), String> {
            let folder = sample_path.parent().ok_or_else(|| t("无效临时目录").to_string())?;
            std::fs::create_dir_all(folder).map_err(|e| tf!("创建临时示例文件失败：{e}", e => e))?;
            std::fs::write(sample_path, "# Marklore\n").map_err(|e| tf!("写入临时示例文件失败：{e}", e => e))?;
            let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            let rundll = PathBuf::from(sys_root).join("System32").join("rundll32.exe");
            let mut param: Vec<u16> = "shell32.dll,OpenAs_RunDLL ".encode_utf16().collect();
            param.extend(sample_path.as_os_str().encode_wide());
            param.push(0);
            let op = wide("open");
            let file: Vec<u16> = rundll.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            // SAFETY: `op`, `file`, and `param` are NUL-terminated UTF-16 buffers outliving the call; directory pointer is null.
            let rc = unsafe { ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), param.as_ptr(), null(), SW_SHOWNORMAL) } as usize;
            if rc > 32 { Ok(()) } else { Err(tf!("启动默认应用选择器失败（{rc}）", rc => rc)) }
        }

        fn set_jump_list(&mut self, app_id: &str, category: &str, items: &[JumpListItem]) -> Result<(), String> {
            win_jumplist::set_jump_list(app_id, category, items)
        }

        fn clear_jump_list(&mut self, app_id: &str) -> Result<(), String> {
            win_jumplist::clear_jump_list(app_id)
        }
    }
}

#[cfg(windows)]
mod win_jumplist {
    use super::JumpListItem;
    use marklore_core::i18n::{t, tf};
    use std::ffi::c_void;
    use std::ptr::null_mut;

    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    type HResult = i32;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const RPC_E_CHANGED_MODE: HResult = 0x8001_0106u32 as i32;
    const VT_LPWSTR: u16 = 31;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
        Guid {
            data1,
            data2,
            data3,
            data4,
        }
    }

    const CLSID_DESTINATION_LIST: Guid =
        guid(0x77f1_0cf0, 0x3db5, 0x4966, [0xb5, 0x20, 0xb7, 0xc5, 0x4f, 0xd3, 0x5e, 0xd6]);
    const IID_ICUSTOM_DESTINATION_LIST: Guid =
        guid(0x6332_debf, 0x87b5, 0x4670, [0x90, 0xc0, 0x5e, 0x57, 0xb4, 0x08, 0xa4, 0x9e]);
    const CLSID_ENUMERABLE_OBJECT_COLLECTION: Guid =
        guid(0x2d34_68c1, 0x36a7, 0x43b6, [0xac, 0x24, 0xd3, 0xf0, 0x2f, 0xd9, 0x60, 0x7a]);
    const IID_IOBJECT_COLLECTION: Guid =
        guid(0x5632_b1a4, 0xe38a, 0x400a, [0x92, 0x8a, 0xd4, 0xcd, 0x63, 0x23, 0x02, 0x95]);
    const IID_IOBJECT_ARRAY: Guid =
        guid(0x92ca_9dcd, 0x5622, 0x4bba, [0xa8, 0x05, 0x5e, 0x9f, 0x54, 0x1b, 0xd8, 0xc9]);
    const CLSID_SHELL_LINK: Guid =
        guid(0x0002_1401, 0x0000, 0x0000, [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
    const IID_ISHELL_LINK_W: Guid =
        guid(0x0002_14f9, 0x0000, 0x0000, [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
    const IID_IPROPERTY_STORE: Guid =
        guid(0x886d_8eeb, 0x8cf2, 0x4446, [0x8d, 0x02, 0xcd, 0xba, 0x1d, 0xbd, 0xcf, 0x99]);

    #[repr(C)]
    struct PropertyKey {
        fmtid: Guid,
        pid: u32,
    }

    const PKEY_TITLE: PropertyKey = PropertyKey {
        fmtid: guid(0xf29f_85e0, 0x4ff9, 0x1068, [0xab, 0x91, 0x08, 0x00, 0x2b, 0x27, 0xb3, 0xd9]),
        pid: 2,
    };

    #[repr(C)]
    struct PropVariant {
        vt: u16,
        w_reserved1: u16,
        w_reserved2: u16,
        w_reserved3: u16,
        pwsz_val: *const u16,
        pad: usize,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> HResult;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> HResult;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> HResult;
    }

    struct ComGuard(bool);

    impl ComGuard {
        fn init() -> Result<Self, String> {
            // SAFETY: Called once on the caller's thread; `pv_reserved` must be null.
            let hr = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED) };
            if hr == 0 || hr == 1 {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(tf!("COM 初始化失败（{}）", format!("0x{:08x}", hr as u32)))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with a succeeding `CoInitializeEx` on the same thread.
                unsafe { CoUninitialize(); }
            }
        }
    }

    struct ComPtr(*mut c_void);

    impl ComPtr {
        fn null() -> Self {
            Self(null_mut())
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0
        }

        fn out_ptr(&mut self) -> *mut *mut c_void {
            &mut self.0
        }

        unsafe fn vtable_slot(&self, slot: usize) -> *const c_void {
            // SAFETY: Caller guarantees `self.0` is a live COM interface pointer whose vtable has at least `slot + 1` entries.
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                *vtbl.add(slot)
            }
        }

        fn query_interface(&self, iid: &Guid) -> Result<ComPtr, HResult> {
            if self.0.is_null() {
                return Err(0x8000_4003u32 as i32); // E_POINTER
            }
            let mut out = ComPtr::null();
            // SAFETY: `self.0` is a non-null live COM interface pointer; `IUnknown::QueryInterface` is vtable slot 0.
            let hr = unsafe {
                let f: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
                    std::mem::transmute(self.vtable_slot(0));
                f(self.0, iid, out.out_ptr())
            };
            if hr >= 0 && !out.0.is_null() { Ok(out) } else { Err(hr) }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned COM interface pointer; `IUnknown::Release` is vtable slot 2.
                unsafe {
                    let f: extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(self.vtable_slot(2));
                    f(self.0);
                }
            }
        }
    }

    fn check_hr(hr: HResult, what: &str) -> Result<(), String> {
        if hr >= 0 {
            Ok(())
        } else {
            Err(tf!("{what}（{code}）", what => what, code => format!("0x{:08x}", hr as u32)))
        }
    }

    fn create_instance(clsid: &Guid, iid: &Guid, what: &str) -> Result<ComPtr, String> {
        let mut ptr = ComPtr::null();
        // SAFETY: COM is initialized by `ComGuard`; callers pass matching CLSID and IID for `ptr`.
        let hr = unsafe {
            CoCreateInstance(clsid, null_mut(), CLSCTX_INPROC_SERVER, iid, ptr.out_ptr())
        };
        check_hr(hr, what)?;
        if ptr.0.is_null() {
            return Err(tf!("{what}（空指针）", what => what));
        }
        Ok(ptr)
    }

    pub fn set_app_user_model_id(app_id: &str) {
        let w = wide_str(app_id);
        // SAFETY: `w` is NUL-terminated UTF-16 outliving the call.
        unsafe { let _ = SetCurrentProcessExplicitAppUserModelID(w.as_ptr()); }
    }

    fn make_shell_link(item: &JumpListItem) -> Result<ComPtr, String> {
        let link = create_instance(&CLSID_SHELL_LINK, &IID_ISHELL_LINK_W, t("创建跳转列表项失败"))?;
        let w_prog = wide_str(&item.program);
        let w_args = wide_str(&item.arguments);
        let w_desc = wide_str(&item.description);
        let w_icon = wide_str(&item.icon_path);
        let w_title = wide_str(&item.title);
        // SAFETY: `link` is a live `IShellLinkW` (slots 20 `SetPath`, 11 `SetArguments`, 7 `SetDescription`,
        // 17 `SetIconLocation`); all wide string buffers are NUL-terminated and outlive the calls.
        unsafe {
            let set_path: extern "system" fn(*mut c_void, *const u16) -> HResult =
                std::mem::transmute(link.vtable_slot(20));
            check_hr(set_path(link.as_ptr(), w_prog.as_ptr()), t("设置程序路径失败"))?;

            let set_args: extern "system" fn(*mut c_void, *const u16) -> HResult =
                std::mem::transmute(link.vtable_slot(11));
            check_hr(set_args(link.as_ptr(), w_args.as_ptr()), t("设置启动参数失败"))?;

            let set_desc: extern "system" fn(*mut c_void, *const u16) -> HResult =
                std::mem::transmute(link.vtable_slot(7));
            check_hr(set_desc(link.as_ptr(), w_desc.as_ptr()), t("设置描述失败"))?;

            let set_icon: extern "system" fn(*mut c_void, *const u16, i32) -> HResult =
                std::mem::transmute(link.vtable_slot(17));
            check_hr(set_icon(link.as_ptr(), w_icon.as_ptr(), item.icon_index), t("设置图标失败"))?;
        }
        let store = link
            .query_interface(&IID_IPROPERTY_STORE)
            .map_err(|hr| tf!("查询属性存储失败（{}）", format!("0x{:08x}", hr as u32)))?;
        let pv = PropVariant {
            vt: VT_LPWSTR,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            pwsz_val: w_title.as_ptr(),
            pad: 0,
        };
        // SAFETY: `store` is a live `IPropertyStore` (slots 6 `SetValue`, 7 `Commit`); `pv` borrows
        // NUL-terminated `w_title` and matches `PROPVARIANT` layout for `VT_LPWSTR`, outliving the calls.
        unsafe {
            let set_val: extern "system" fn(*mut c_void, *const PropertyKey, *const PropVariant) -> HResult =
                std::mem::transmute(store.vtable_slot(6));
            check_hr(set_val(store.as_ptr(), &PKEY_TITLE, &pv), t("写入标题失败"))?;

            let commit: extern "system" fn(*mut c_void) -> HResult =
                std::mem::transmute(store.vtable_slot(7));
            check_hr(commit(store.as_ptr()), t("提交属性失败"))?;
        }
        Ok(link)
    }

    pub fn set_jump_list(app_id: &str, category: &str, items: &[JumpListItem]) -> Result<(), String> {
        let _com = ComGuard::init()?;
        let dest = create_instance(
            &CLSID_DESTINATION_LIST,
            &IID_ICUSTOM_DESTINATION_LIST,
            t("创建跳转列表失败"),
        )?;
        let w_app = wide_str(app_id);
        let w_cat = wide_str(category);
        let mut min_slots: u32 = 0;
        let mut removed = ComPtr::null();
        // SAFETY: `dest` is a live `ICustomDestinationList` (slots 3 `SetAppID`, 4 `BeginList`);
        // `w_app` is NUL-terminated UTF-16 and `removed` receives an owned `IObjectArray`.
        unsafe {
            let set_app_id: extern "system" fn(*mut c_void, *const u16) -> HResult =
                std::mem::transmute(dest.vtable_slot(3));
            check_hr(set_app_id(dest.as_ptr(), w_app.as_ptr()), t("设置跳转列表 AppID 失败"))?;

            let begin_list: extern "system" fn(*mut c_void, *mut u32, *const Guid, *mut *mut c_void) -> HResult =
                std::mem::transmute(dest.vtable_slot(4));
            check_hr(
                begin_list(dest.as_ptr(), &mut min_slots, &IID_IOBJECT_ARRAY, removed.out_ptr()),
                t("开始编辑跳转列表失败"),
            )?;
        }
        let _ = removed;

        let res: Result<(), String> = (|| {
            let coll = create_instance(
                &CLSID_ENUMERABLE_OBJECT_COLLECTION,
                &IID_IOBJECT_COLLECTION,
                t("创建跳转列表集合失败"),
            )?;
            let limit = if min_slots > 0 {
                (min_slots as usize).min(items.len())
            } else {
                items.len()
            };
            for item in &items[..limit] {
                let link = make_shell_link(item)?;
                // SAFETY: `coll` is a live `IObjectCollection` (slot 5 `AddObject`); `link` is a live `IShellLinkW`.
                unsafe {
                    let add_obj: extern "system" fn(*mut c_void, *mut c_void) -> HResult =
                        std::mem::transmute(coll.vtable_slot(5));
                    check_hr(add_obj(coll.as_ptr(), link.as_ptr()), t("添加跳转列表项失败"))?;
                }
            }
            let array = coll
                .query_interface(&IID_IOBJECT_ARRAY)
                .map_err(|hr| tf!("获取跳转列表数组失败（{}）", format!("0x{:08x}", hr as u32)))?;
            // SAFETY: `dest` is a live `ICustomDestinationList` (slots 5 `AppendCategory`, 8 `CommitList`);
            // `w_cat` is NUL-terminated UTF-16 and `array` is a live `IObjectArray`.
            unsafe {
                let append_cat: extern "system" fn(*mut c_void, *const u16, *mut c_void) -> HResult =
                    std::mem::transmute(dest.vtable_slot(5));
                check_hr(
                    append_cat(dest.as_ptr(), w_cat.as_ptr(), array.as_ptr()),
                    t("添加跳转列表分类失败"),
                )?;

                let commit: extern "system" fn(*mut c_void) -> HResult =
                    std::mem::transmute(dest.vtable_slot(8));
                check_hr(commit(dest.as_ptr()), t("提交跳转列表失败"))?;
            }
            Ok(())
        })();

        if res.is_err() {
            // SAFETY: `dest` is a live `ICustomDestinationList` (slot 11 `AbortList`).
            unsafe {
                let abort: extern "system" fn(*mut c_void) -> HResult =
                    std::mem::transmute(dest.vtable_slot(11));
                let _ = abort(dest.as_ptr());
            }
        }
        res
    }

    pub fn clear_jump_list(app_id: &str) -> Result<(), String> {
        let _com = ComGuard::init()?;
        let dest = create_instance(
            &CLSID_DESTINATION_LIST,
            &IID_ICUSTOM_DESTINATION_LIST,
            t("创建跳转列表失败"),
        )?;
        let w_app = wide_str(app_id);
        // SAFETY: `dest` is a live `ICustomDestinationList` (slot 10 `DeleteList`); `w_app` is NUL-terminated UTF-16.
        unsafe {
            let delete_list: extern "system" fn(*mut c_void, *const u16) -> HResult =
                std::mem::transmute(dest.vtable_slot(10));
            check_hr(delete_list(dest.as_ptr(), w_app.as_ptr()), t("清空跳转列表失败"))
        }
    }
}

pub fn init_app_user_model_id(scripted: bool) {
    let dry_run = scripted
        || cfg!(test)
        || std::env::var_os("MARKLORE_DESKTOP_DRY_RUN").is_some_and(|v| v == "1");
    if dry_run {
        return;
    }
    #[cfg(windows)]
    win_jumplist::set_app_user_model_id(APP_USER_MODEL_ID);
}

impl crate::shell::Shell {
    pub(crate) fn start_tray(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        self.desktop.attach_tray(window, cx);
        self.desktop.set_tray_close_checked(crate::settings::current().close_to_tray);
        self.desktop.refresh_status();
        cx.observe_window_activation(window, |shell, window, cx| {
            if window.is_window_active() {
                shell.desktop.refresh_status();
                shell.check_disk_on_focus(window, cx);
                if shell.settings_panel.is_some() {
                    cx.notify();
                }
            }
        }).detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |shell, cx| shell.request_tray_close(window, cx)).unwrap_or(true)
        });
        self.start_updates(cx);
    }

    pub(crate) fn request_tray_close(
        &mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>,
    ) -> bool {
        self.close_or_hide(crate::settings::current().close_to_tray, window, cx)
    }

    /// A window started by opening a file (`kept_session`) quits even with
    /// `to_tray`: left in the tray, it would answer the next normal start in
    /// place of the saved tabs.
    fn close_or_hide(
        &mut self, to_tray: bool, window: &mut gpui::Window, cx: &mut gpui::Context<Self>,
    ) -> bool {
        if !self.accepting_input() {
            return false;
        }
        let hide = to_tray && !self.disk.closing && self.disk.kept_session.is_none();
        if hide && self.hide_to_tray_with_flush(window, cx) {
            return false;
        }
        self.request_window_close(window, cx)
    }

    pub(crate) fn hide_to_tray_with_flush(
        &mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>,
    ) -> bool {
        if self.desktop.status.portable_busy || !self.desktop.tray_available() {
            return false;
        }
        if !self.accepting_input() {
            return false;
        }
        if self.has_pending_save_close() || self.tree_ops_busy() || self.tree_dialog.is_some() {
            self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
            return false;
        }
        if matches!(
            self.settle_index_titles_before_leaving(window, cx),
            Some((_, crate::indexview::UnfinishedTitle::Renaming | crate::indexview::UnfinishedTitle::WillRename))
        ) {
            self.show_toast(t("文件正在保存，请完成后再关闭"), false, cx);
            return false;
        }
        let _ = self.flush_session_for_close(cx);
        self.save_window_bounds(window, cx);
        self.desktop.hide_to_tray()
    }

    pub(crate) fn set_close_to_tray(
        &mut self, enabled: bool, window: &mut gpui::Window, cx: &mut gpui::Context<Self>,
    ) {
        let mut next = crate::settings::current();
        next.close_to_tray = enabled;
        self.desktop.set_tray_close_checked(enabled);
        self.apply_settings(next, window, cx);
    }

    /// The page a rename was handed in on, while its tab is open.
    pub(crate) fn index_rename_page(&self, orig: &crate::treedialogs::IndexRenameOrigin) -> Option<gpui::Entity<crate::editor::Editor>> {
        self.tabs.iter().find(|t| t.editor_id() == Some(orig.editor_id)).and_then(|t| t.editor().cloned())
    }

    /// Closes the title that was handed in and returns the line of its entry.
    pub(crate) fn clear_queued_index_title(
        &mut self,
        orig: &crate::treedialogs::IndexRenameOrigin,
        cx: &mut gpui::Context<Self>,
    ) -> Option<usize> {
        self.index_rename_page(orig)?.update(cx, |e, cx| {
            let line = e.title_edit().filter(|f| f.waiting_for(&orig.request)).and_then(|f| f.line());
            e.settle_index_rename(&orig.request, crate::indexview::RenameEnd::Done, false, None, cx);
            line
        })
    }

    pub(crate) fn fail_index_rename(
        &mut self,
        orig: crate::treedialogs::IndexRenameOrigin,
        reason: Option<&str>,
        end: crate::indexview::RenameEnd,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(msg) = reason {
            self.show_toast(msg.to_string(), false, cx);
        }
        let can_focus = self.can_return_index_rename_focus(orig.editor_id, window, cx);
        if let Some(ed) = self.index_rename_page(&orig) {
            ed.update(cx, |e, cx| {
                e.settle_index_rename(&orig.request, end, can_focus, Some(window), cx);
            });
        } else if !self.blocks_shell_keys(cx)
            && self.accepting_input()
            && window.focused(cx).is_none_or(|now| now == self.focus)
        {
            self.restore_focus_origin(window, cx);
        }
    }

    /// The highest-priority unfinished index title across every tab:
    /// `Renaming` > `WillRename` > `Held` > `Label`.
    pub(crate) fn any_unfinished_index_title(
        &self,
        cx: &gpui::App,
    ) -> Option<(crate::tabs::TabId, crate::indexview::UnfinishedTitle)> {
        use crate::indexview::UnfinishedTitle;
        let rank = |state: UnfinishedTitle| match state {
            UnfinishedTitle::Renaming => 3u8,
            UnfinishedTitle::WillRename => 2,
            UnfinishedTitle::Held(_) => 1,
            UnfinishedTitle::Label => 0,
        };
        let mut best: Option<(crate::tabs::TabId, UnfinishedTitle, u8)> = None;
        for tab in &self.tabs {
            let Some(ed) = tab.editor() else { continue };
            let Some(state) = ed.read(cx).unfinished_index_title() else { continue };
            let r = rank(state);
            if best.is_none_or(|(_, _, prev)| r > prev) {
                best = Some((tab.id, state, r));
            }
        }
        best.map(|(id, state, _)| (id, state))
    }

    /// Commits pending edits on the active editor and any background tab's index title,
    /// then reports the highest-priority unfinished index title remaining.
    pub(crate) fn settle_index_titles_before_leaving(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Option<(crate::tabs::TabId, crate::indexview::UnfinishedTitle)> {
        let active_id = self.editor().map(|e| e.entity_id());
        if let Some(editor) = self.editor().cloned() {
            editor.update(cx, |e, cx| e.commit_before_leaving(window, cx));
        }
        let others: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|t| t.editor().cloned())
            .filter(|ed| Some(ed.entity_id()) != active_id && ed.read(cx).title_edit().is_some())
            .collect();
        for ed in others {
            ed.update(cx, |e, cx| {
                e.commit_index_inline_edits(window, cx);
            });
        }
        self.any_unfinished_index_title(cx)
    }

    /// Shows the tab with an unfinished index title (or toasts for a rename under way).
    /// False when none prevents leaving.
    fn stay_for_index_title(
        &mut self,
        busy_msg: &'static str,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        use crate::indexview::UnfinishedTitle;
        let Some((id, state)) = self.any_unfinished_index_title(cx) else { return false };
        match state {
            UnfinishedTitle::Renaming | UnfinishedTitle::WillRename => {
                self.close_settings(window, cx);
                self.show_toast(busy_msg, false, cx);
                true
            }
            UnfinishedTitle::Held(why) => {
                self.close_settings(window, cx);
                if let Some(ix) = self.index_of_tab(id) {
                    self.activate(ix, window, cx);
                }
                self.show_toast(why, false, cx);
                true
            }
            UnfinishedTitle::Label => false,
        }
    }

    pub(crate) fn quit_from_pipe(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        if self.disk.closing {
            return;
        }
        if self.desktop.status.portable_busy || self.has_pending_save_close() || self.tree_ops_busy() || self.tree_dialog.is_some() {
            self.desktop.restore_hidden_window();
            if !self.desktop.dry_run && !crate::appshell::scripted() {
                window.activate_window();
            }
            // Refused: says what is still going on.
            self.request_window_close(window, cx);
            return;
        }
        if matches!(
            self.any_unfinished_index_title(cx),
            Some((
                _,
                crate::indexview::UnfinishedTitle::Renaming
                    | crate::indexview::UnfinishedTitle::WillRename
                    | crate::indexview::UnfinishedTitle::Held(_)
            ))
        ) {
            return self.quit_from_tray(window, cx);
        }
        let _ = self.settle_index_titles_before_leaving(window, cx);
        let flush_err = if self.disk.session_on {
            self.flush_session_for_close(cx)
        } else if self.tabs.iter().any(|tab| tab.has_changes(cx)) {
            self.flush_session_for_restart(cx).err()
        } else {
            None
        };
        // Asks before it quits.
        if flush_err.is_some() || !crate::ai_settings::access_in_force() {
            self.quit_from_tray(window, cx);
            return;
        }
        self.save_window_bounds(window, cx);
        self.disk.closing = true;
        self.disk.quit_after_close = true;
        self.finish_window_close(window, cx);
    }

    pub(crate) fn quit_from_tray(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        self.desktop.restore_hidden_window();
        if !self.desktop.dry_run && !crate::appshell::scripted() {
            window.activate_window();
        }
        // Settings show a data move under way; they stay open when the quit is refused for it.
        if !self.desktop.status.portable_busy {
            self.close_settings(window, cx);
        }
        self.disk.quit_after_close = true;
        if self.request_window_close(window, cx) {
            self.finish_window_close(window, cx);
        } else if !self.asks_to_close_window() {
            self.disk.quit_after_close = false;
        }
    }

    fn flush_session_for_restart(&mut self, cx: &gpui::App) -> Result<bool, String> {
        self.disk.session_debounce = None;
        self.disk.session_written.clear();
        self.save_session_now(cx)
    }

    pub(crate) fn switch_portable(&mut self, enable: bool, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let save_busy = self.has_pending_save_close() || self.tree_ops_busy();
        let has_dirty = self.tabs.iter().any(|tab| tab.has_changes(cx));
        match decide_portable_switch(self.desktop.status.portable_busy, save_busy, has_dirty) {
            RestartGate::Ignore => return,
            RestartGate::Refuse(msg) => {
                self.close_settings(window, cx);
                self.show_toast(msg, false, cx);
                return;
            }
            RestartGate::Proceed => {}
        }
        if self.desktop.dry_run {
            self.desktop.status.portable = if enable { PortableStatus::On } else { PortableStatus::Off };
            cx.notify();
            return;
        }
        let Some(paths) = portable::paths() else { return };
        let _ = self.settle_index_titles_before_leaving(window, cx);
        if self.stay_for_index_title(t("文件正在保存，请完成后再切换便携模式"), window, cx) {
            return;
        }
        if let Err(error) = self.flush_session_for_restart(cx) {
            self.close_settings(window, cx);
            self.show_toast(tf!("保存会话失败：{error}", error => error), false, cx);
            return;
        }
        self.desktop.status.portable_busy = true;
        self.save_window_bounds(window, cx);
        let settings = crate::settings::current();
        let session = self.capture_session(cx);
        cx.notify();
        let move_paths = paths.clone();
        let task = cx.background_executor().spawn(async move { move_paths.switch(enable) });
        cx.spawn_in(window, async move |shell, cx| {
            let result = task.await;
            let _ = shell.update_in(cx, |shell, window, cx| {
                shell.desktop.status.portable_busy = false;
                shell.close_settings(window, cx);
                match result {
                    Ok(()) => {
                        let changed = portable_switch_changed(
                            settings != crate::settings::current(),
                            session != shell.capture_session(cx),
                        );
                        if changed {
                            let message = match paths.cancel_switch(enable) {
                                Ok(()) => t("迁移期间有修改，请重试").into(),
                                Err(error) => tf!("撤销便携模式切换失败：{error}", error => error),
                            };
                            shell.show_toast(message, false, cx);
                        } else {
                            cx.restart();
                        }
                    }
                    Err(error) => shell.show_toast(tf!("切换便携模式失败：{error}", error => error), false, cx),
                }
                cx.notify();
            });
        }).detach();
    }

    /// At start (Electron `startUpdates`): how the last update went, then one
    /// quiet check after 5 s when automatic checks are on and due (>= 24 h).
    pub(crate) fn start_updates(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.desktop.status.update.available {
            return;
        }
        let auto_due = || {
            let s = crate::settings::current();
            update::should_auto_check(
                s.check_updates,
                crate::appshell::scripted(),
                s.last_update_check,
                update::now_epoch_secs(),
            )
        };
        let auto = auto_due();
        let settle = cx.background_executor().spawn(async move {
            std::env::current_exe().ok().and_then(|exe| update::settle(&exe))
        });
        cx.spawn(async move |shell, cx| {
            if let Some(message) = settle.await {
                crate::log(&format!("update: {message}"));
                let _ = shell.update(cx, |shell, cx| shell.show_toast(message, false, cx));
            }
            if auto {
                cx.background_executor().timer(std::time::Duration::from_millis(update::CHECK_DELAY_MS)).await;
                let _ = shell.update(cx, |shell, cx| {
                    if auto_due() {
                        shell.check_for_update(true, cx);
                    }
                });
            }
        }).detach();
    }

    /// The row's main button: check, then update (or download page if read-only), then restart.
    pub(crate) fn update_action(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        match self.desktop.status.update.action() {
            update::UpdateAction::Restart => {
                self.restart_for_update(window, cx);
            }
            update::UpdateAction::OpenPage => {
                if let Err(error) = self.desktop.open_update_page() {
                    self.show_toast(error, false, cx);
                }
            }
            update::UpdateAction::Download => self.download_update(window, cx),
            update::UpdateAction::Check => self.check_for_update(false, cx),
        }
    }

    /// Asks GitHub for the latest release. A quiet (automatic) check says
    /// only that a newer version exists, never that the network failed.
    pub(crate) fn check_for_update(&mut self, quiet: bool, cx: &mut gpui::Context<Self>) {
        if self.desktop.status.portable_busy {
            return;
        }
        let status = &mut self.desktop.status.update;
        if !status.available || status.busy() || status.ready.is_some() {
            return;
        }
        status.checking = true;
        if !quiet {
            status.error = None;
        }
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let release = update::fetch_release();
            let writable = std::env::current_exe()
                .ok()
                .is_none_or(|exe| update::can_replace_in_place(&exe));
            (release, writable)
        });
        cx.spawn(async move |shell, cx| {
            let (result, writable) = task.await;
            let _ = shell.update(cx, |shell, cx| {
                let checked_ok = result.is_ok();
                let message = {
                    let status = &mut shell.desktop.status.update;
                    status.checking = false;
                    let msg = match result {
                        Ok(release) => {
                            status.error = None;
                            status.set_release(release, writable);
                            match status.offer() {
                                // Electron reports a found version after the start-up check;
                                // a pressed check shows it on the button.
                                Some(offer) => quiet.then(|| update_found_toast(&offer.version)),
                                None => (!quiet).then(|| status.note()),
                            }
                        }
                        Err(error) => {
                            crate::log(&format!("update: check failed: {error}"));
                            // Nobody asked for a quiet check: the version row stays as it is.
                            if !quiet {
                                status.error = Some(error.clone());
                            }
                            (!quiet).then_some(error)
                        }
                    };
                    crate::log(&format!("update: check → {}", status.summary()));
                    msg
                };
                if checked_ok
                    && !shell.desktop.status.portable_busy
                    && let Some(now) = update::now_epoch_secs()
                {
                    if let Err(e) = crate::settings::save_last_update_check(shell.settings_path(), now) {
                        crate::log(&format!("update: save check time failed: {e}"));
                    }
                }
                if let Some(message) = message {
                    shell.show_toast(message, false, cx);
                }
                cx.notify();
            });
        }).detach();
    }

    /// Downloads, checks and puts the new version in place, then restarts as
    /// Electron's one click does; unsaved notes come back as drafts.
    pub(crate) fn download_update(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let status = &mut self.desktop.status.update;
        let Some(release) = status.offer().cloned().filter(|_| !status.busy() && status.ready.is_none()) else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else { return };
        status.downloading = Some(0);
        status.error = None;
        cx.notify();
        let progress = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let (shared, finished, version) = (progress.clone(), done.clone(), release.version.clone());
        let task = cx.background_executor().spawn(async move {
            let result = update::prepare(&release, &exe, &shared);
            finished.store(true, Ordering::Release);
            result
        });
        cx.spawn_in(window, async move |shell, cx| {
            while !done.load(Ordering::Acquire) {
                cx.background_executor().timer(std::time::Duration::from_millis(update::PROGRESS_MS)).await;
                let percent = progress.load(Ordering::Relaxed);
                let _ = shell.update(cx, |shell, cx| {
                    shell.desktop.status.update.downloading = Some(percent);
                    cx.notify();
                });
            }
            let result = task.await;
            let _ = shell.update_in(cx, |shell, window, cx| {
                let status = &mut shell.desktop.status.update;
                status.downloading = None;
                match result {
                    Ok(()) => shell.finish_download(version, window, cx),
                    Err(err) => {
                        let page_only = err.is_read_only_dir();
                        let error = err.into_message();
                        crate::log(&format!("update: v{version} failed: {error}"));
                        if page_only {
                            status.page_only = true;
                        }
                        status.error = Some(error.clone());
                        shell.show_toast(error, false, cx);
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    /// The new version is in place: says so, then restarts. What keeps it from
    /// restarting is told last, in place of the first message.
    fn finish_download(&mut self, version: String, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        crate::log(&format!("update: v{version} in place"));
        self.show_toast(tf!("v{version} 已下载，重新启动后生效", version => version), false, cx);
        self.desktop.status.update.ready = Some(version);
        self.restart_for_update(window, cx);
    }

    /// Takes in what is typed, then restarts on the version put in place. A
    /// title typed on an index page starts its rename only after this call, so
    /// the restart is decided after that: it waits for a rename under way.
    pub(crate) fn restart_for_update(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let _ = self.settle_index_titles_before_leaving(window, cx);
        cx.defer_in(window, |shell, window, cx| {
            shell.restart_when_saved(window, cx);
        });
    }

    /// Restarts unless files are being written, keeping dirty tabs as recovery drafts.
    pub(crate) fn restart_when_saved(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> bool {
        let save_busy = self.has_pending_save_close() || self.tree_ops_busy();
        let has_dirty = self.tabs.iter().any(|tab| tab.has_changes(cx));
        match decide_update_restart(
            self.desktop.status.update.ready.is_some(),
            self.desktop.status.portable_busy,
            save_busy,
            has_dirty,
        ) {
            RestartGate::Ignore => return false,
            RestartGate::Refuse(msg) => {
                self.show_toast(msg, false, cx);
                return false;
            }
            RestartGate::Proceed => {}
        }
        if self.stay_for_index_title(t("文件正在保存，请完成后再重新启动"), window, cx) {
            return false;
        }
        if crate::appshell::scripted() && std::env::var_os(RESTART_SCRIPT_ENV).is_none() {
            crate::log("update: no restart script for a scripted run");
            return false;
        }
        self.save_window_bounds(window, cx);
        if let Err(error) = self.flush_session_for_restart(cx) {
            self.show_toast(tf!("保存会话失败：{error}", error => error), false, cx);
            return false;
        }
        crate::log("update: restarting");
        cx.restart();
        true
    }

    #[cfg(windows)]
    fn tray_action(&mut self, action: tray::Action, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        match action {
            tray::Action::Show | tray::Action::Settings => {
                self.desktop.show_from_tray();
                window.activate_window();
                if matches!(action, tray::Action::Settings) {
                    self.open_settings(Some(crate::settings_ui::PageId::System), window, cx);
                }
            }
            tray::Action::Hide => {
                self.hide_to_tray_with_flush(window, cx);
            }
            tray::Action::ToggleClose => {
                self.set_close_to_tray(!crate::settings::current().close_to_tray, window, cx);
            }
            tray::Action::ToggleStartup => {
                self.desktop.refresh_startup();
                let enabled = !self.desktop.status.startup.for_this_copy();
                if let Err(error) = self.desktop.set_startup(enabled) {
                    self.desktop.show_from_tray();
                    window.activate_window();
                    self.show_toast(error, false, cx);
                }
                cx.notify();
            }
            tray::Action::Quit => self.quit_from_tray(window, cx),
        }
    }
}

pub struct DesktopState {
    os: Box<dyn DesktopOs>,
    pub executable: String,
    pub status: AssociationStatus,
    last_jump_list: Option<Vec<JumpListItem>>,
    last_jump_list_lang: Option<marklore_core::i18n::Lang>,
    pub dry_run: bool,
    #[cfg(windows)]
    native_tray: Option<tray::Tray>,
    hidden_in_tray: bool,
}

impl DesktopState {
    pub fn new(scripted: bool) -> Self {
        let dry_run = scripted
            || cfg!(test)
            || std::env::var_os("MARKLORE_DESKTOP_DRY_RUN").is_some_and(|v| v == "1");
        let exe = current_exe_string();
        let exe_for_os = if dry_run && !is_windows_abs_path(&exe) {
            r"C:\Program Files\Marklore\marklore-gate.exe".to_string()
        } else {
            exe
        };
        let os: Box<dyn DesktopOs> = if dry_run {
            Box::new(RecordingOs::default())
        } else {
            #[cfg(windows)]
            {
                Box::new(win_os::WinOs)
            }
            #[cfg(not(windows))]
            {
                Box::new(UnsupportedOs)
            }
        };
        Self::with_os(exe_for_os, dry_run, os).with_updates(scripted)
    }

    fn with_updates(mut self, scripted: bool) -> Self {
        self.status.update = UpdateStatus::new(scripted);
        self
    }

    /// The release's page (Electron's "更新说明").
    pub(crate) fn open_update_page(&mut self) -> Result<(), String> {
        let page = self.status.update.page().to_string();
        let checked = validate_update_page_uri(&page)?;
        self.os.open_external_uri(checked)
    }

    pub(crate) fn open_data_dir(&mut self) -> Result<(), String> {
        let path = self.status.data_dir.path.trim();
        if path.is_empty() {
            return Err(t("未找到数据目录").into());
        }
        marklore_core::treeops::reveal_in_explorer(Path::new(path), true, self.dry_run)
            .map_err(|e| tf!("打开数据目录失败：{e}", e => e))
    }

    pub fn with_os(executable: String, dry_run: bool, os: Box<dyn DesktopOs>) -> Self {
        let mut state = Self {
            os,
            executable,
            status: AssociationStatus::default(),
            last_jump_list: None,
            last_jump_list_lang: None,
            dry_run,
            #[cfg(windows)]
            native_tray: None,
            hidden_in_tray: false,
        };
        state.refresh_status();
        state
    }

    pub(crate) fn attach_tray(&mut self, window: &gpui::Window, cx: &gpui::Context<crate::shell::Shell>) {
        if self.dry_run {
            return;
        }
        #[cfg(windows)]
        {
            let weak = cx.weak_entity();
            let async_window = window.to_async(cx);
            self.native_tray = tray::Tray::new(move |action| {
                let weak = weak.clone();
                async_window.spawn(async move |cx| {
                    let _ = cx.update(|window, cx| {
                        let _ = weak.update(cx, |shell, cx| shell.tray_action(action, window, cx));
                    });
                }).detach();
            });
        }
        #[cfg(not(windows))]
        let _ = (window, cx);
    }

    pub(crate) fn tray_available(&self) -> bool {
        if self.dry_run {
            return true;
        }
        #[cfg(windows)]
        return self.native_tray.as_ref().is_some_and(tray::Tray::available);
        #[cfg(not(windows))]
        false
    }

    pub(crate) fn hide_to_tray(&mut self) -> bool {
        if self.status.portable_busy || !self.tray_available() {
            return false;
        }
        #[cfg(windows)]
        if let Some(tray) = &self.native_tray {
            if !tray.hide() {
                return false;
            }
        }
        self.hidden_in_tray = true;
        true
    }

    pub(crate) fn show_from_tray(&mut self) {
        #[cfg(windows)]
        if let Some(tray) = &self.native_tray {
            tray.show();
        } else if !self.dry_run {
            tray::show_gpui_window();
        }
        self.hidden_in_tray = false;
    }

    pub(crate) fn restore_hidden_window(&mut self) {
        if self.hidden_in_tray {
            self.show_from_tray();
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn hidden_in_tray(&self) -> bool {
        self.hidden_in_tray
    }

    fn set_tray_close_checked(&self, _checked: bool) {
        #[cfg(windows)]
        if let Some(tray) = &self.native_tray {
            tray.set_close_checked(_checked);
        }
    }

    pub fn refresh_status(&mut self) -> &AssociationStatus {
        let supported = self.os.is_supported();
        let portable = if self.dry_run {
            if self.status.portable == PortableStatus::On { PortableStatus::On } else { PortableStatus::Off }
        } else {
            portable::status()
        };
        let portable_busy = self.status.portable_busy;
        let data_dir = if self.dry_run && !portable::is_initialized() {
            self.status.data_dir.clone()
        } else {
            portable::info()
        };
        let tray_available = self.tray_available();
        let update = std::mem::take(&mut self.status.update);
        if !supported {
            self.status = AssociationStatus {
                supported: false,
                executable: self.executable.clone(),
                registered: false,
                registered_here: false,
                defaults: Vec::new(),
                startup: LoginStatus::Unavailable,
                portable,
                portable_busy,
                data_dir,
                tray_available,
                update,
            };
            return &self.status;
        }
        let registration = self.os.reg_query_sz(REGISTERED_APPS, Some(APPLICATION_NAME));
        let command = self
            .os
            .reg_query_sz(&format!(r"{CLASSES}\{PROG_ID}\shell\open\command"), None);
        let expected_cmd = format!("\"{}\" \"%1\"", self.executable);
        let mut defaults = Vec::with_capacity(EXTENSIONS.len() + OTHER_EXTENSIONS.len());
        for (other, list) in [(false, EXTENSIONS.as_slice()), (true, OTHER_EXTENSIONS.as_slice())] {
            for &ext in list {
                let key = format!(
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice"
                );
                let owner = self.os.reg_query_sz(&key, Some("ProgId"));
                defaults.push(ExtDefault {
                    extension: ext,
                    other,
                    ours: owner.as_deref().is_some_and(|p| p == PROG_ID || p == OTHER_PROG_ID),
                    known: owner.is_some(),
                });
            }
        }
        self.status = AssociationStatus {
            supported: true,
            executable: self.executable.clone(),
            registered: registration.as_deref() == Some(CAPABILITIES_REL),
            registered_here: command.as_deref() == Some(expected_cmd.as_str()),
            defaults,
            startup: login::status(&*self.os, &self.executable),
            portable,
            portable_busy,
            data_dir,
            tray_available,
            update,
        };
        self.sync_tray_startup();
        &self.status
    }

    fn refresh_startup(&mut self) {
        self.status.startup = login::status(&*self.os, &self.executable);
        self.sync_tray_startup();
    }

    fn sync_tray_startup(&self) {
        #[cfg(windows)]
        if let Some(tray) = &self.native_tray {
            tray.set_login_checked(self.status.startup.for_this_copy());
        }
    }

    pub(crate) fn set_startup(&mut self, enabled: bool) -> Result<(), String> {
        let result = login::set_startup(&mut *self.os, &self.executable, enabled);
        self.refresh_startup();
        result
    }

    pub(crate) fn open_startup_settings(&mut self) -> Result<(), String> {
        login::open_settings(&mut *self.os)
    }

    fn apply_reg_ops(&mut self, ops: &[RegOp]) -> Result<(), String> {
        for op in ops {
            match op {
                RegOp::Set { key, name, kind, data } => {
                    self.os.reg_set(key, name.as_deref(), *kind, data)?;
                }
                RegOp::DeleteValue { key, name } => self.os.reg_delete_value(key, name),
                RegOp::DeleteTree { key } => self.os.reg_delete_tree(key),
                RegOp::DeleteKeyIfEmpty { key } => self.os.reg_delete_key_if_empty(key),
            }
        }
        Ok(())
    }

    pub fn register(&mut self, other_formats: bool) -> Result<(), String> {
        if !self.os.is_supported() {
            return Err(t("仅 Windows 支持文件关联").to_string());
        }
        let ops = registration_ops(&self.executable, other_formats)?;
        self.apply_reg_ops(&ops)?;
        if !other_formats {
            self.apply_reg_ops(&other_unregister_ops())?;
        }
        self.apply_reg_ops(&legacy_unregister_ops())?;
        self.os.notify_assoc_changed();
        self.refresh_status();
        Ok(())
    }

    #[cfg(any(feature = "shot", test))]
    pub fn unregister(&mut self) -> Result<(), String> {
        if !self.os.is_supported() {
            return Err(t("仅 Windows 支持文件关联").to_string());
        }
        self.apply_reg_ops(&unregister_ops())?;
        self.os.notify_assoc_changed();
        self.refresh_status();
        Ok(())
    }

    pub fn set_other_formats(&mut self, enabled: bool) -> Result<(), String> {
        if !self.os.is_supported() {
            return Ok(());
        }
        if !enabled {
            self.apply_reg_ops(&other_unregister_ops())?;
            self.os.notify_assoc_changed();
            self.refresh_status();
            return Ok(());
        }
        let expected_cmd = format!("\"{}\" \"%1\"", self.executable);
        let registered_here = self
            .os
            .reg_query_sz(&format!(r"{CLASSES}\{PROG_ID}\shell\open\command"), None)
            .as_deref()
            == Some(expected_cmd.as_str());
        if registered_here {
            self.register(true)?;
        } else {
            self.refresh_status();
        }
        Ok(())
    }

    pub fn open_defaults(&mut self) -> Result<(), String> {
        if !self.os.is_supported() {
            return Err(t("仅 Windows 支持默认应用设置").to_string());
        }
        if self.os.windows_build() >= WIN11_MIN_BUILD {
            let uri = format!("ms-settings:defaultapps?registeredAppUser={APPLICATION_NAME}");
            return self.os.open_external_uri(&uri);
        }
        let sample = std::env::temp_dir().join("Marklore").join("Marklore.md");
        self.os.launch_open_as(&sample)
    }

    pub fn refresh_jump_list(&mut self, recent_paths: &[PathBuf]) -> Result<(), String> {
        self.refresh_jump_list_for_lang(recent_paths, marklore_core::i18n::lang())
    }

    fn refresh_jump_list_for_lang(
        &mut self,
        recent_paths: &[PathBuf],
        lang: marklore_core::i18n::Lang,
    ) -> Result<(), String> {
        if !self.os.is_supported() {
            return Ok(());
        }
        let items = build_jump_list_items(&self.executable, recent_paths);
        if self.last_jump_list.as_ref() == Some(&items) && self.last_jump_list_lang == Some(lang) {
            return Ok(());
        }
        if items.is_empty() {
            self.os.clear_jump_list(APP_USER_MODEL_ID)?;
        } else {
            let category = match lang {
                marklore_core::i18n::Lang::Zh => JUMP_LIST_CATEGORY,
                marklore_core::i18n::Lang::En => {
                    marklore_core::i18n::lookup_en(JUMP_LIST_CATEGORY).unwrap_or(JUMP_LIST_CATEGORY)
                }
            };
            self.os.set_jump_list(APP_USER_MODEL_ID, category, &items)?;
        }
        self.last_jump_list = Some(items);
        self.last_jump_list_lang = Some(lang);
        Ok(())
    }

    #[cfg(any(feature = "shot", test))]
    pub fn last_jump_list(&self) -> &[JumpListItem] {
        self.last_jump_list.as_deref().unwrap_or(&[])
    }

    #[cfg(any(feature = "shot", test))]
    pub fn dry_run_log(&self) -> Vec<String> {
        self.os.format_log()
    }
}

#[cfg(test)]
pub(crate) const TRAY_SETTINGS_LABEL: &str = "系统与更新设置…"; // i18n-key

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestartGate {
    Proceed,
    Ignore,
    Refuse(&'static str),
}

pub(crate) fn decide_portable_switch(portable_busy: bool, save_busy: bool, has_dirty_tabs: bool) -> RestartGate {
    let _ = has_dirty_tabs;
    if portable_busy {
        RestartGate::Ignore
    } else if save_busy {
        RestartGate::Refuse(t("文件正在保存，请完成后再切换便携模式"))
    } else {
        RestartGate::Proceed
    }
}

pub(crate) fn decide_update_restart(
    update_ready: bool,
    portable_busy: bool,
    save_busy: bool,
    has_dirty_tabs: bool,
) -> RestartGate {
    let _ = has_dirty_tabs;
    if !update_ready || portable_busy {
        RestartGate::Ignore
    } else if save_busy {
        RestartGate::Refuse(t("文件正在保存，请完成后再重新启动"))
    } else {
        RestartGate::Proceed
    }
}

pub(crate) fn portable_switch_changed(settings_changed: bool, session_changed: bool) -> bool {
    settings_changed || session_changed
}

pub(crate) fn update_found_toast(version: &str) -> String {
    tf!("有新版本 v{version}：设置 → 系统与更新 → 版本", version => version)
}

#[cfg(feature = "shot")]
pub(crate) fn tray_icon_info() -> Result<String, String> {
    #[cfg(windows)]
    {
        tray::tray_icon_info()
    }
    #[cfg(not(windows))]
    {
        Err("tray-icon is only supported on Windows".into())
    }
}

fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| crate::appshell::plain_path(&p).to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn validate_update_page_uri(uri: &str) -> Result<&str, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || !matches!(marklore_core::http::split_url(trimmed), Some((true, _, _, _)))
    {
        return Err(t("无效的更新页面链接").into());
    }
    Ok(trimmed)
}

fn validate_external_uri(uri: &str) -> Result<&str, String> {
    let trimmed = uri.trim();
    if let Ok(ok) = validate_update_page_uri(trimmed) {
        return Ok(ok);
    }
    if let Some(rest) = trimmed.strip_prefix("ms-settings:")
        && !rest.is_empty()
        && !rest.contains('\\')
        && trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        return Ok(trimmed);
    }
    Err(t("拒绝打开不受支持的链接协议").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "shot")]
    #[test]
    fn only_a_normally_started_window_closes_to_the_tray() {
        let mut cx = gpui::TestAppContext::single();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: gpui::px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path =
            std::env::temp_dir().join(format!("marklore-tray-close-test-{}.cfg", std::process::id()));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert!(!s.close_or_hide(true, window, cx));
                assert!(s.desktop.hidden_in_tray && !s.disk.closing);

                s.desktop.show_from_tray();
                s.disk.kept_session = Some(crate::session::Session::default());
                assert!(s.close_or_hide(true, window, cx));
                assert!(!s.desktop.hidden_in_tray && s.disk.closing);
            });
        });
    }

    #[test]
    fn script_mode_disables_single_instance_unless_test_pipe_set() {
        if std::env::var_os(PIPE_ENV).is_none() {
            assert_eq!(resolve_pipe_name(true), None);
            assert!(resolve_pipe_name(false).is_some());
        }
    }

    #[test]
    fn pipe_name_for_data_dir_keys_by_normalized_path_and_auto_env() {
        let a = pipe_name_for_data_dir(Path::new(r"\\?\D:\Marklore\DataA\"));
        let b = pipe_name_for_data_dir(Path::new(r"d:/marklore/dataa"));
        let c = pipe_name_for_data_dir(Path::new(r"D:\Marklore\DataB"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("marklore-gate-"));

        assert_eq!(
            resolve_pipe_name_with(true, Some(std::ffi::OsStr::new("auto")), Some(Path::new(r"D:\Marklore\DataA"))),
            Some(a.clone())
        );
        assert_eq!(resolve_pipe_name_with(true, None, Some(Path::new(r"D:\Marklore\DataA"))), None);
        assert_eq!(
            resolve_pipe_name_with(false, None, Some(Path::new(r"D:\Marklore\DataA"))),
            Some(a)
        );
    }

    #[test]
    fn different_data_dirs_run_side_by_side_and_unresponsive_pipe_is_contended() {
        let dir = std::env::temp_dir().join(format!("marklore-pipe-iso-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_a = dir.join("a");
        let dir_b = dir.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let pipe_a = pipe_name_for_data_dir(&dir_a);
        let pipe_b = pipe_name_for_data_dir(&dir_b);
        assert_ne!(pipe_a, pipe_b);

        let cwd = dir.clone();
        let p_a = match try_acquire_named(&pipe_a, &cwd, false, &[]) {
            SingleInstance::Primary(g, _i) => g,
            _ => panic!("expected primary A"),
        };
        let p_b = match try_acquire_named(&pipe_b, &cwd, false, &[]) {
            SingleInstance::Primary(g, _i) => g,
            _ => panic!("expected primary B alongside A"),
        };
        drop(p_a);
        drop(p_b);

        // An unresponsive listener causes timeout/contention -> SingleInstance::Contended (never Disabled).
        #[cfg(unix)]
        {
            let stale_pipe = format!("marklore-stalled-{}", std::process::id());
            let sock = unix_pipe::socket_path(&stale_pipe);
            let _ = std::fs::remove_file(&sock);
            let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            let res = try_acquire_named(&stale_pipe, &cwd, false, &[]);
            assert!(matches!(res, SingleInstance::Contended), "expected Contended");
            let _ = std::fs::remove_file(&sock);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_executable_rejected() {
        assert!(validate_executable("marklore-gate.exe").is_err());
        assert!(validate_executable(r#"C:\Bad"Path\marklore.exe"#).is_err());
        assert!(validate_executable("C:\\Bad\nPath\\marklore.exe").is_err());
        assert!(validate_executable(r"D:\Marklore\marklore-gate.exe").is_ok());
        assert!(validate_executable(r"\\server\share\marklore-gate.exe").is_ok());
    }

    #[test]
    fn registration_ops_match_electron_integration_mjs() {
        let exe = r"D:\Marklore\marklore-gate.exe";
        let md_ops = registration_ops(exe, false).unwrap();
        assert_eq!(
            md_ops,
            vec![
                reg_set(r"HKCU\Software\Classes\Marklore.Markdown".into(), None, RegValueKind::RegSz, "Markdown 文档"),
                reg_set(r"HKCU\Software\Classes\Marklore.Markdown\DefaultIcon".into(), None, RegValueKind::RegSz, r#""D:\Marklore\marklore-gate.exe",0"#),
                reg_set(r"HKCU\Software\Classes\Marklore.Markdown\shell\open\command".into(), None, RegValueKind::RegSz, r#""D:\Marklore\marklore-gate.exe" "%1""#),
                reg_set(r"HKCU\Software\Marklore\Capabilities".into(), Some("ApplicationName"), RegValueKind::RegSz, "Marklore"),
                reg_set(r"HKCU\Software\Marklore\Capabilities".into(), Some("ApplicationDescription"), RegValueKind::RegSz, "离线 Markdown 笔记阅读与编辑"),
                reg_set(r"HKCU\Software\Marklore\Capabilities\FileAssociations".into(), Some(".md"), RegValueKind::RegSz, "Marklore.Markdown"),
                reg_set(r"HKCU\Software\Marklore\Capabilities\FileAssociations".into(), Some(".markdown"), RegValueKind::RegSz, "Marklore.Markdown"),
                reg_set(r"HKCU\Software\Classes\.md\OpenWithProgids".into(), Some("Marklore.Markdown"), RegValueKind::RegNone, ""),
                reg_set(r"HKCU\Software\Classes\.markdown\OpenWithProgids".into(), Some("Marklore.Markdown"), RegValueKind::RegNone, ""),
                reg_set(r"HKCU\Software\RegisteredApplications".into(), Some("Marklore"), RegValueKind::RegSz, r"Software\Marklore\Capabilities"),
            ]
        );

        let all_ops = registration_ops(exe, true).unwrap();
        assert_eq!(all_ops.len(), 17);
        assert!(all_ops.contains(&reg_set(r"HKCU\Software\Classes\Marklore.Other".into(), None, RegValueKind::RegSz, "Diff / Patch 文件")));
        assert!(all_ops.contains(&reg_set(r"HKCU\Software\Marklore\Capabilities\FileAssociations".into(), Some(".diff"), RegValueKind::RegSz, "Marklore.Other")));
        assert!(all_ops.contains(&reg_set(r"HKCU\Software\Classes\.patch\OpenWithProgids".into(), Some("Marklore.Other"), RegValueKind::RegNone, "")));
    }

    #[test]
    fn unregister_removes_all_registered_keys_and_updates_status() {
        let exe = r"D:\Marklore\marklore-gate.exe".to_string();
        let mut state = DesktopState::with_os(exe, true, Box::new(RecordingOs::default()));
        assert!(!state.status.registered);
        assert!(!state.status.registered_here);
        assert_eq!(state.status.register_button_label(), "注册");

        state.register(true).unwrap();
        assert!(state.status.registered);
        assert!(state.status.registered_here);
        assert_eq!(state.status.register_button_label(), "更新");
        let log = state.dry_run_log();
        assert!(log.iter().any(|l| l.contains(r#"REG ADD "HKCU\Software\RegisteredApplications" /v "Marklore" /t REG_SZ /d "Software\Marklore\Capabilities" /f"#)));
        assert!(log.iter().any(|l| l == "SHChangeNotify SHCNE_ASSOCCHANGED"));

        state.unregister().unwrap();
        assert!(!state.status.registered);
        assert!(!state.status.registered_here);
        assert_eq!(state.status.register_button_label(), "注册");
        let log = state.dry_run_log();
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Classes\Marklore.Markdown" /tree /f"#));
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Marklore\Capabilities" /tree /f"#));
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Marklore" /ifempty /f"#));
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\RegisteredApplications" /v "Marklore" /f"#));
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Classes\.md\OpenWithProgids" /v "Marklore.Markdown" /f"#));
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Classes\.diff\OpenWithProgids" /v "Marklore.Other" /f"#));
    }

    #[test]
    fn other_formats_toggle_follows_existing_registration() {
        let exe = r"D:\Marklore\marklore-gate.exe".to_string();
        let mut state = DesktopState::with_os(exe, true, Box::new(RecordingOs::default()));

        // Turning on before registration does not register Markdown or Other.
        state.set_other_formats(true).unwrap();
        assert!(!state.status.registered);
        assert!(state.dry_run_log().is_empty());

        // Registering Markdown only cleans up Other; toggling Other on re-registers it.
        state.register(false).unwrap();
        assert!(state.status.registered_here);
        state.set_other_formats(true).unwrap();
        let log = state.dry_run_log();
        assert!(log.iter().any(|l| l.contains(r#"HKCU\Software\Classes\Marklore.Other"#) && l.starts_with("REG ADD")));

        state.set_other_formats(false).unwrap();
        let log = state.dry_run_log();
        assert!(log.iter().any(|l| l == r#"REG DELETE "HKCU\Software\Classes\Marklore.Other" /tree /f"#));
    }

    #[test]
    fn open_defaults_uses_ms_settings_on_win11_and_open_as_on_win10() {
        let exe = r"D:\Marklore\marklore-gate.exe".to_string();
        let mut win11 = DesktopState::with_os(exe.clone(), true, Box::new(RecordingOs::default()));
        win11.open_defaults().unwrap();
        assert_eq!(
            win11.dry_run_log(),
            vec!["OPEN_URI ms-settings:defaultapps?registeredAppUser=Marklore"]
        );

        let mut os10 = RecordingOs::default();
        os10.build = 19045;
        let mut win10 = DesktopState::with_os(exe, true, Box::new(os10));
        win10.open_defaults().unwrap();
        let log = win10.dry_run_log();
        assert_eq!(log.len(), 1);
        assert!(log[0].starts_with("LAUNCH rundll32.exe shell32.dll,OpenAs_RunDLL "));
        assert!(log[0].ends_with("Marklore.md"));
    }

    #[test]
    fn build_jump_list_items_caps_at_eight_and_strips_verbatim_prefix() {
        let exe = r"D:\Marklore\marklore-gate.exe";
        let mut paths = Vec::new();
        for i in 0..10 {
            paths.push(PathBuf::from(format!(r"\\?\D:\notes\note-{i}.md")));
        }
        let items = build_jump_list_items(exe, &paths);
        assert_eq!(items.len(), JUMP_LIST_LIMIT);
        assert_eq!(items[0].title, "note-0.md");
        assert_eq!(items[0].description, r"D:\notes\note-0.md");
        assert_eq!(items[0].program, exe);
        assert_eq!(items[0].arguments, r#""D:\notes\note-0.md""#);
        assert_eq!(items[0].icon_path, exe);
        assert_eq!(items[0].icon_index, 0);
        assert_eq!(items[7].title, "note-7.md");
    }

    #[test]
    fn refresh_jump_list_records_set_skips_unchanged_and_clears_when_empty() {
        let exe = r"D:\Marklore\marklore-gate.exe".to_string();
        let mut state = DesktopState::with_os(exe, true, Box::new(RecordingOs::default()));

        let paths = vec![
            PathBuf::from(r"\\?\D:\notes\alpha.md"),
            PathBuf::from(r"D:\notes\beta.md"),
        ];
        state.refresh_jump_list(&paths).unwrap();
        assert_eq!(state.last_jump_list().len(), 2);
        assert_eq!(
            state.dry_run_log(),
            vec![r#"JUMPLIST SET app=io.marklore.desktop category="最近打开" count=2 items=[alpha.md,beta.md]"#]
        );

        // Unchanged recent list does not rewrite the jump list.
        state.refresh_jump_list(&paths).unwrap();
        assert_eq!(state.dry_run_log().len(), 1);

        // Switching language republishes with the translated category even for the same paths.
        state
            .refresh_jump_list_for_lang(&paths, marklore_core::i18n::Lang::En)
            .unwrap();
        assert_eq!(
            state.dry_run_log().last().map(String::as_str),
            Some(r#"JUMPLIST SET app=io.marklore.desktop category="Recent" count=2 items=[alpha.md,beta.md]"#)
        );

        // Clearing recent notes deletes the jump list.
        state.refresh_jump_list(&[]).unwrap();
        assert!(state.last_jump_list().is_empty());
        assert_eq!(
            state.dry_run_log(),
            vec![
                r#"JUMPLIST SET app=io.marklore.desktop category="最近打开" count=2 items=[alpha.md,beta.md]"#,
                r#"JUMPLIST SET app=io.marklore.desktop category="Recent" count=2 items=[alpha.md,beta.md]"#,
                "JUMPLIST CLEAR app=io.marklore.desktop",
            ]
        );
    }

    #[test]
    fn tray_and_update_labels_use_current_settings_wording() {
        let toast = update_found_toast("0.8.0");
        assert!(toast.contains("系统与更新"));
        assert!(!toast.contains("后台与系统"));
        assert_eq!(TRAY_SETTINGS_LABEL, "系统与更新设置…");
        assert!(!TRAY_SETTINGS_LABEL.contains("后台与系统"));
        #[cfg(windows)]
        assert_eq!(TRAY_SETTINGS_LABEL, tray::SETTINGS_MENU_LABEL);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_update_takes_what_is_typed_and_tells_why_it_does_not_restart() {
        let mut cx = gpui::TestAppContext::single();
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path =
            std::env::temp_dir().join(format!("marklore-update-restart-test-{}.cfg", std::process::id()));
        let saved_settings = settings_path.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(window, cx);
                let editor = s.editor().cloned().expect("the new note");
                editor.update(cx, |ed, cx| {
                    ed.open_prop_pair_editor(0, crate::propcard::PropEdit::First, window, cx);
                    ed.prop_key_input.update(cx, |input, cx| input.set_text("status", cx));
                    ed.prop_value_input.update(cx, |input, cx| input.set_text("draft", cx));
                });

                // A save begins with what is taken in, so the new version has to wait.
                let saving = cx.entity();
                window.defer(cx, move |_, cx| saving.update(cx, |s, _| s.set_save_close_active(true)));
                s.finish_download("99.0.0".into(), window, cx);
                assert!(editor.read(cx).note_text().contains("status: draft"));
                assert_eq!(s.desktop.status.update.ready.as_deref(), Some("99.0.0"));
            });
        });
        vcx.run_until_parked();
        let toast = |s: &crate::shell::Shell| s.toast.as_ref().map(|t| t.message.clone());
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert_eq!(toast(s).as_deref(), Some("文件正在保存，请完成后再重新启动"));
                s.set_save_close_active(false);
                s.desktop.status.portable_busy = true;
                s.finish_download("99.0.0".into(), window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                // Nothing else to tell: the first message stays.
                assert_eq!(toast(s).as_deref(), Some("v99.0.0 已下载，重新启动后生效"));
                crate::settings::set(crate::settings::Settings { window_bounds: None, ..crate::settings::current() });
                s.desktop.status.portable_busy = false;
                s.restart_for_update(window, cx);
            });
        });
        vcx.run_until_parked();
        // Nothing in the way: the place of the window is kept before it restarts.
        vcx.update(|_, _| assert!(crate::settings::current().window_bounds.is_some()));
        let _ = std::fs::remove_file(saved_settings);
    }

    #[test]
    fn restart_decisions_allow_dirty_tabs_and_block_active_saves() {
        assert_eq!(decide_portable_switch(false, false, false), RestartGate::Proceed);
        assert_eq!(decide_portable_switch(false, false, true), RestartGate::Proceed);
        assert_eq!(decide_portable_switch(true, false, true), RestartGate::Ignore);
        assert!(matches!(decide_portable_switch(false, true, true), RestartGate::Refuse(_)));

        assert_eq!(decide_update_restart(true, false, false, false), RestartGate::Proceed);
        assert_eq!(decide_update_restart(true, false, false, true), RestartGate::Proceed);
        assert_eq!(decide_update_restart(false, false, false, true), RestartGate::Ignore);
        assert_eq!(decide_update_restart(true, true, false, true), RestartGate::Ignore);
        assert!(matches!(decide_update_restart(true, false, true, true), RestartGate::Refuse(_)));

        assert!(!portable_switch_changed(false, false));
        assert!(portable_switch_changed(true, false));
        assert!(portable_switch_changed(false, true));
    }

    #[test]
    fn open_update_page_and_external_uri_refuse_non_https_schemes() {
        assert_eq!(
            super::validate_update_page_uri("https://github.com/eigenfold/marklore/releases"),
            Ok("https://github.com/eigenfold/marklore/releases")
        );
        for bad in [
            "",
            "http://example.com/releases",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "cmd:/c calc",
            r"\\evil\share\tool.exe",
            r"C:\Windows\notepad.exe",
            "https://example.com/a\nb",
            "ms-settings:startupapps",
        ] {
            assert!(super::validate_update_page_uri(bad).is_err(), "expected refusal for {bad:?}");
        }

        let mut os = RecordingOs::default();
        assert!(os.open_external_uri("https://github.com/eigenfold/marklore/releases").is_ok());
        assert!(os.open_external_uri("ms-settings:defaultapps?registeredAppUser=Marklore").is_ok());
        for bad in [
            "http://example.com/",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            r"ms-settings:foo\bar",
            "ms-settings:",
            "https://example.com/a b",
        ] {
            assert!(os.open_external_uri(bad).is_err(), "expected refusal for {bad:?}");
        }
        assert_eq!(
            os.ops,
            vec![
                OsOp::OpenExternalUri("https://github.com/eigenfold/marklore/releases".into()),
                OsOp::OpenExternalUri("ms-settings:defaultapps?registeredAppUser=Marklore".into()),
            ]
        );

        let mut state = DesktopState::with_os(
            r"C:\Program Files\Marklore\marklore-gate.exe".into(),
            true,
            Box::new(RecordingOs::default()),
        );
        state.open_update_page().unwrap();
        assert_eq!(
            state.dry_run_log(),
            vec!["OPEN_URI https://github.com/eigenfold/marklore/releases"]
        );
    }

    #[test]
    fn macos_startup_alert_passes_text_via_argv_and_parses_retry() {
        let hostile = "line1 \"quoted\" \\ 'single' $(rm -rf /)\nline2";

        let ok_args = super::macos_alert_args(hostile, false);
        assert_eq!(ok_args.len(), 5);
        assert_eq!(ok_args[0], "-e");
        assert!(ok_args[1].contains("on run argv"));
        assert!(ok_args[1].contains("display alert"));
        assert!(!ok_args[1].contains(hostile));
        assert_eq!(ok_args[2], "Marklore");
        assert_eq!(ok_args[3], hostile);

        let retry_args = super::macos_alert_args(hostile, true);
        assert_eq!(retry_args.len(), 6);
        assert_eq!(retry_args[0], "-e");
        assert!(!retry_args[1].contains(hostile));
        assert_eq!(retry_args[2], "Marklore");
        assert_eq!(retry_args[3], hostile);
        assert_ne!(retry_args[4], retry_args[5]);

        assert_eq!(super::parse_macos_alert_output(true, b"retry\n", true), super::RetryChoice::Retry);
        assert_eq!(super::parse_macos_alert_output(true, b"exit\n", true), super::RetryChoice::Exit);
        assert_eq!(super::parse_macos_alert_output(true, b"retry\n", false), super::RetryChoice::Exit);
        assert_eq!(super::parse_macos_alert_output(false, b"retry\n", true), super::RetryChoice::Exit);
    }

    #[test]
    fn single_instance_guard_drop_bounds_hung_listener_thread() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let guard = super::SingleInstanceGuard {
            stop: Arc::new(AtomicBool::new(false)),
            inbox: HandoffInbox::default(),
            wake_target: String::new(),
            thread: Some(thread),
            join_timeout: std::time::Duration::from_millis(120),
        };
        let started = std::time::Instant::now();
        drop(guard);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "guard drop should return boundedly even when listener hangs, took {elapsed:?}"
        );
        assert!(
            elapsed >= std::time::Duration::from_millis(80),
            "guard drop returned before waiting out bounded timeout: {elapsed:?}"
        );
        drop(tx);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn quit_from_tray_sets_quit_after_close_and_cancel_clears_it() {
        let mut cx = gpui::TestAppContext::single();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: gpui::px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path =
            std::env::temp_dir().join(format!("marklore-quit-after-close-test-{}.cfg", std::process::id()));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.disk.quit_prompt = Some(crate::session::QuitPrompt::Dirty);
                s.disk.quit_after_close = true;
                s.answer_quit_prompt(crate::session::QuitChoice::Cancel, window, cx);
                assert!(!s.disk.quit_after_close);
                assert!(!s.disk.closing);

                // While the data moves a quit is refused, and says why.
                s.desktop.status.portable_busy = true;
                for quit in [crate::shell::Shell::quit_from_tray, crate::shell::Shell::quit_from_pipe] {
                    s.toast = None;
                    quit(s, window, cx);
                    let said = s.toast.as_ref().map(|t| t.message.clone());
                    assert_eq!(said.as_deref(), Some(t("正在迁移数据，完成后重启 Marklore")));
                    assert!(!s.disk.quit_after_close && !s.disk.closing);
                }
                s.desktop.status.portable_busy = false;

                s.quit_from_tray(window, cx);
                assert!(s.disk.quit_after_close);
                assert!(s.disk.closing);
            });
        });
    }

    #[test]
    fn pipe_handoff_transfers_arguments_to_primary() {
        let pipe = format!("marklore-test-{}-{}", std::process::id(), 1);
        let cwd = PathBuf::from(r"/tmp/marklore-handoff-cwd");
        let primary = try_acquire_named(&pipe, &cwd, false, &[]);
        let (guard, inbox) = match primary {
            SingleInstance::Primary(g, i) => (g, i),
            SingleInstance::Forwarded => panic!("unexpected forwarded"),
            SingleInstance::Contended => panic!("unexpected contended"),
            SingleInstance::Disabled => panic!("single instance disabled in test"),
        };

        let second = try_acquire_named(
            &pipe,
            &cwd,
            false,
            &[PathBuf::from("rel.md"), PathBuf::from("-ignored"), PathBuf::from("/abs/note.md")],
        );
        assert!(matches!(second, SingleInstance::Forwarded));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let received = loop {
            let item = {
                let mut s = inbox.0.lock().unwrap();
                s.queue.pop_front()
            };
            if let Some(handoff) = item {
                break handoff;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for pipe message");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(
            received,
            Handoff {
                paths: vec![cwd.join("rel.md"), PathBuf::from("/abs/note.md")],
                background: false,
                quit: false,
            }
        );
        drop(guard);
    }

    #[test]
    fn background_second_instance_handoff_preserves_flag_and_show_decision() {
        assert!(!should_show_on_second_instance(true, &[]));
        assert!(!should_show_on_second_instance(true, &[PathBuf::from("image.png")]));
        assert!(should_show_on_second_instance(true, &[PathBuf::from("note.md")]));
        assert!(should_show_on_second_instance(false, &[]));

        let pipe = format!("marklore-test-bg-{}", std::process::id());
        let cwd = PathBuf::from(r"/tmp/marklore-handoff-cwd");
        let (guard, inbox) = match try_acquire_named(&pipe, &cwd, false, &[]) {
            SingleInstance::Primary(g, i) => (g, i),
            _ => panic!("expected primary"),
        };

        assert!(matches!(try_acquire_named(&pipe, &cwd, true, &[]), SingleInstance::Forwarded));
        assert!(matches!(
            try_acquire_named(&pipe, &cwd, true, &[PathBuf::from("open.md")]),
            SingleInstance::Forwarded
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut received = Vec::new();
        while received.len() < 2 {
            if let Some(h) = inbox.0.lock().unwrap().queue.pop_front() {
                received.push(h);
                continue;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for background handoffs");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(received[0], Handoff { paths: vec![], background: true, quit: false });
        assert!(!should_show_on_second_instance(received[0].background, &received[0].paths));
        assert_eq!(received[1], Handoff { paths: vec![cwd.join("open.md")], background: true, quit: false });
        assert!(should_show_on_second_instance(received[1].background, &received[1].paths));
        drop(guard);
    }

    #[test]
    fn pipe_quit_request_delivers_quit_without_opening_paths() {
        let cwd = PathBuf::from(r"/tmp/marklore-quit-cwd");
        assert_eq!(
            resolve_handoff(&cwd, &[QUIT_ARG.into()]),
            Handoff { paths: vec![], background: false, quit: true }
        );

        let pipe = format!("marklore-test-quit-{}", std::process::id());
        let (guard, inbox) = match try_acquire_named(&pipe, &cwd, false, &[]) {
            SingleInstance::Primary(g, i) => (g, i),
            _ => panic!("expected primary"),
        };

        assert!(send_quit_to_pipe(&pipe));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let s = inbox.0.lock().unwrap();
            assert!(s.queue.is_empty(), "quit must not enter open-paths queue");
            if s.quit_requested {
                break;
            }
            drop(s);
            assert!(std::time::Instant::now() < deadline, "timed out waiting for pipe quit");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        drop(guard);
        assert!(!send_quit_to_pipe(&pipe));
    }

    #[test]
    fn resolve_open_urls_decodes_file_urls_and_ignores_other_schemes() {
        let urls = vec![
            "file:///tmp/My%20Notes/%E4%B8%AD%E6%96%87%201.md".to_string(),
            "file://localhost/tmp/a%23b%3Fc.md?foo=1#bar".to_string(),
            "FILE:///tmp/upper.md".to_string(),
            "https://example.com/a.md".to_string(),
            "marklore://open".to_string(),
            "file://remote-host/share/a.md".to_string(),
        ];
        assert_eq!(
            super::resolve_open_urls(&urls),
            vec![
                PathBuf::from("/tmp/My Notes/中文 1.md"),
                PathBuf::from("/tmp/a#b?c.md"),
                PathBuf::from("/tmp/upper.md"),
            ]
        );
    }
}
