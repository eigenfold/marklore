use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use marklore_core::export::ExportError;
use marklore_core::i18n::{t, tf};

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STARTF_USESHOWWINDOW: u32 = 0x0000_0001;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const JOB_BASIC_ACCOUNTING: u32 = 1;
const JOB_EXTENDED_LIMIT: u32 = 9;
const JOB_KILL_ON_CLOSE: u32 = 0x0000_2000;
const PRINT_TIMEOUT_MS: u32 = 30_000;

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    geometry: [u32; 7],
    flags: u32,
    show_window: u16,
    reserved_bytes: u16,
    reserved_ptr: *mut u8,
    std_handles: [RawHandle; 3],
}

#[repr(C)]
struct ProcessInfo {
    process: RawHandle,
    thread: RawHandle,
    process_id: u32,
    thread_id: u32,
}

#[repr(C)]
struct BasicJobLimits {
    time_limits: [i64; 2],
    flags: u32,
    working_set_sizes: [usize; 2],
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct JobLimits {
    basic: BasicJobLimits,
    io_counters: [u64; 6],
    memory_limits_and_peaks: [usize; 4],
}

#[repr(C)]
struct JobAccounting {
    times: [i64; 4],
    page_faults: u32,
    total_processes: u32,
    active_processes: u32,
    terminated_processes: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(job: RawHandle, class: u32, info: *const c_void, size: u32) -> i32;
    fn QueryInformationJobObject(
        job: RawHandle, class: u32, info: *mut c_void, size: u32, returned: *mut u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
    fn CreateProcessW(
        application: *const u16, command: *mut u16, process_attrs: *const c_void,
        thread_attrs: *const c_void, inherit_handles: i32, flags: u32, environment: *const c_void,
        cwd: *const u16, startup: *const StartupInfo, info: *mut ProcessInfo,
    ) -> i32;
    fn ResumeThread(thread: RawHandle) -> u32;
    fn WaitForSingleObject(handle: isize, timeout_ms: u32) -> u32;
    fn GetExitCodeProcess(process: RawHandle, exit_code: *mut u32) -> i32;
    fn TerminateProcess(process: RawHandle, exit_code: u32) -> i32;
}

fn append_argument(command: &mut Vec<u16>, arg: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    command.push(QUOTE);
    let mut slashes = 0;
    for ch in arg.encode_wide() {
        if ch == SLASH {
            slashes += 1;
            continue;
        }
        command.extend(std::iter::repeat_n(SLASH, if ch == QUOTE { slashes * 2 + 1 } else { slashes }));
        command.push(ch);
        slashes = 0;
    }
    command.extend(std::iter::repeat_n(SLASH, slashes * 2));
    command.push(QUOTE);
}

pub(super) fn run_with_timeout(
    exe: &Path,
    cwd: &Path,
    args: &[OsString],
    timeout_ms: u32,
    cancel: Option<&AtomicBool>,
) -> Result<(), ExportError> {
    let exe_path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let cwd: Vec<u16> = cwd.as_os_str().encode_wide().chain([0]).collect();
    let mut command = Vec::new();
    append_argument(&mut command, exe.as_os_str());
    for arg in args {
        command.push(b' ' as u16);
        append_argument(&mut command, arg);
    }
    command.push(0);

    // Start suspended so every Chromium process starts in the private job.
    // The last job handle closing also cleans up on failure or app exit.
    let mut limits: JobLimits = unsafe { zeroed() };
    limits.basic.flags = JOB_KILL_ON_CLOSE;
    let mut startup: StartupInfo = unsafe { zeroed() };
    startup.size = size_of::<StartupInfo>() as u32;
    startup.flags = STARTF_USESHOWWINDOW; // SW_HIDE (0).
    let mut info: ProcessInfo = unsafe { zeroed() };
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(super::print_error(io::Error::last_os_error()));
    }
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let job_handle = job.as_raw_handle();
    if unsafe {
        SetInformationJobObject(
            job_handle, JOB_EXTENDED_LIMIT, (&limits as *const JobLimits).cast(),
            size_of::<JobLimits>() as u32,
        )
    } == 0
        || unsafe {
            CreateProcessW(
                exe_path.as_ptr(), command.as_mut_ptr(), null(), null(), 0,
                CREATE_SUSPENDED | CREATE_NO_WINDOW, null(), cwd.as_ptr(), &startup, &mut info,
            )
        } == 0
    {
        return Err(super::print_error(io::Error::last_os_error()));
    }
    let process = unsafe { OwnedHandle::from_raw_handle(info.process) };
    let thread = unsafe { OwnedHandle::from_raw_handle(info.thread) };
    if unsafe { AssignProcessToJobObject(job_handle, process.as_raw_handle()) } == 0 {
        let error = io::Error::last_os_error();
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        return Err(super::print_error(error));
    }
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(super::print_error(io::Error::last_os_error()));
    }

    let timeout_ms = timeout_ms.max(PRINT_TIMEOUT_MS);
    let started = Instant::now();
    let result = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break Err(ExportError::cancelled());
        }
        let elapsed_ms = started.elapsed().as_millis();
        if elapsed_ms >= timeout_ms as u128 {
            break Err(ExportError::new(tf!(
                "导出排版超过 {} 秒，请减少所选笔记后重试",
                timeout_ms / 1000
            )));
        }
        let rem = (timeout_ms as u128 - elapsed_ms).min(100) as u32;
        match unsafe { WaitForSingleObject(process.as_raw_handle() as isize, rem) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
                    break Err(super::print_error(io::Error::last_os_error()));
                } else if code != 0 {
                    break Err(ExportError::new(t("无效的 PDF 导出结果")));
                } else {
                    break Ok(());
                }
            }
            WAIT_TIMEOUT => continue,
            _ => break Err(super::print_error(io::Error::last_os_error())),
        }
    };
    // Wait for the children to release the profile before the temp dir drops.
    let drained = drain_job(job_handle);
    result.and(drained.map_err(super::print_error))
}

fn drain_job(job: RawHandle) -> io::Result<()> {
    if unsafe { TerminateJobObject(job, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut accounting: JobAccounting = unsafe { zeroed() };
        if unsafe {
            QueryInformationJobObject(
                job, JOB_BASIC_ACCOUNTING, (&mut accounting as *mut JobAccounting).cast(),
                size_of::<JobAccounting>() as u32, std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if accounting.active_processes == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(t("无法关闭 PDF 排版进程")));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
