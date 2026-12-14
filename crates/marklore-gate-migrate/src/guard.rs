//! Process-in-use and folder-safety guards (never modifies the source profile).

use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use marklore_ai::store::{SESSION_STALE, now};
use marklore_core::excluded::excluded_key;
#[cfg(windows)]
use marklore_core::excluded::strip_verbatim_prefix;

/// Refuses to run when source/destination are invalid, overlap, or appear in
/// use by an Electron Marklore or native gate process (or active AI MCP server).
pub fn check_folders_idle(from: &Path, to: &Path) -> Result<(), String> {
    if !from.is_dir() {
        return Err(format!(
            "Source Electron profile folder does not exist or is not a directory: {}",
            from.display()
        ));
    }
    if from.join("marklore-gate.settings").is_file() || from.join("marklore-gate.session").is_file() {
        return Err(format!(
            "Source folder looks like a native gate folder rather than an Electron profile: {}",
            from.display()
        ));
    }
    let from_key = norm_dir_key(from);
    let to_key = norm_dir_key(to);
    if from_key == to_key {
        return Err(format!(
            "Source and destination folders must be different: {}",
            from.display()
        ));
    }

    check_active_ai_sessions(&from.join("ai/sessions"), from)?;
    check_active_ai_sessions(&to.join("marklore-gate.ai/sessions"), to)?;
    check_electron_locks(from)?;
    check_running_executables(&from_key, to, &to_key)?;
    Ok(())
}

fn norm_dir_key(path: &Path) -> String {
    let abs = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    excluded_key(&abs.to_string_lossy())
}

fn check_active_ai_sessions(sessions_dir: &Path, label_dir: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(sessions_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(format!(
                "Could not inspect AI sessions in {}: {e}",
                sessions_dir.display()
            ));
        }
    };
    let now_ms = now();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(pid) = val["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else {
            continue;
        };
        let ts = val["alive"]
            .as_str()
            .or_else(|| val["active"].as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis());
        let fresh = ts.is_some_and(|at| now_ms - at <= SESSION_STALE);
        if fresh && is_pid_alive(pid) {
            return Err(format!(
                "Refusing to run: an active Marklore AI session (PID {pid}) is using {}",
                label_dir.display()
            ));
        }
    }
    Ok(())
}

fn check_electron_locks(from: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let singleton = from.join("SingletonLock");
        if let Ok(target) = fs::read_link(&singleton) {
            let s = target.to_string_lossy();
            if let Some((_, pid_str)) = s.rsplit_once('-')
                && let Ok(pid) = pid_str.parse::<u32>()
                && is_pid_alive(pid)
            {
                return Err(format!(
                    "Refusing to run: Electron Marklore (PID {pid}) holds SingletonLock in {}",
                    from.display()
                ));
            }
        }
        for rel in ["lockfile", "Local Storage/leveldb/LOCK"] {
            let lock_path = from.join(rel);
            if lock_path.is_file() && unix_lock_held(&lock_path) {
                return Err(format!(
                    "Refusing to run: an Electron Marklore process holds {} in {}",
                    rel,
                    from.display()
                ));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        for rel in ["lockfile", "Local Storage/leveldb/LOCK"] {
            let lock_path = from.join(rel);
            if !lock_path.is_file() {
                continue;
            }
            match fs::OpenOptions::new().read(true).share_mode(0).open(&lock_path) {
                Ok(_) => {}
                Err(e) if e.raw_os_error() == Some(32) => {
                    return Err(format!(
                        "Refusing to run: an Electron Marklore process holds {} in {}",
                        rel,
                        from.display()
                    ));
                }
                Err(_) => {}
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn unix_lock_held(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    #[repr(C)]
    struct Flock {
        l_type: i16,
        l_whence: i16,
        l_start: i64,
        l_len: i64,
        l_pid: i32,
    }
    const O_RDONLY: i32 = 0;
    #[cfg(target_os = "linux")]
    const F_GETLK: i32 = 5;
    #[cfg(target_os = "macos")]
    const F_GETLK: i32 = 7;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const F_GETLK: i32 = 5;
    const F_WRLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    const SEEK_SET: i16 = 0;
    unsafe extern "C" {
        fn open(path: *const i8, oflag: i32, ...) -> i32;
        fn close(fd: i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let fd = unsafe { open(c_path.as_ptr(), O_RDONLY) };
    if fd < 0 {
        return false;
    }
    let mut fl = Flock {
        l_type: F_WRLCK,
        l_whence: SEEK_SET,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    let rc = unsafe { fcntl(fd, F_GETLK, &mut fl) };
    unsafe { close(fd) };
    rc == 0 && fl.l_type != F_UNLCK
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        unsafe extern "system" {
            fn OpenProcess(desired_access: u32, inherit: i32, process_id: u32) -> isize;
            fn GetExitCodeProcess(process: isize, exit_code: *mut u32) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 || handle == -1 {
            return false;
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
        unsafe { CloseHandle(handle) };
        ok && code == STILL_ACTIVE
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(1) // EPERM: exists
    }
}

fn check_running_executables(
    from_key: &str,
    to: &Path,
    to_key: &str,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        for (pid, exe_path) in running_marklore_processes() {
            if pid == std::process::id() {
                continue;
            }
            let Some(name) = exe_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let Some(exe_dir) = exe_path.parent() else { continue };
            let exe_key = norm_dir_key(exe_dir);
            let portable_key = norm_dir_key(&exe_dir.join("data"));
            if lower == "marklore-gate.exe" {
                if exe_key == *to_key || portable_key == *to_key {
                    return Err(format!(
                        "Refusing to run: marklore-gate.exe (PID {pid}) is running from {}",
                        to.display()
                    ));
                }
            } else if lower == "marklore.exe"
                && (exe_key == *from_key
                    || portable_key == *from_key
                    || exe_key == *to_key
                    || portable_key == *to_key)
            {
                return Err(format!(
                    "Refusing to run: Electron Marklore.exe (PID {pid}) is running with {}",
                    strip_verbatim_prefix(&exe_dir.to_string_lossy())
                ));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (from_key, to, to_key);
    }
    Ok(())
}

#[cfg(windows)]
fn running_marklore_processes() -> Vec<(u32, PathBuf)> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(desired_access: u32, inherit: i32, process_id: u32) -> isize;
        fn QueryFullProcessImageNameW(
            process: isize,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap == 0 {
        return Vec::new();
    }
    let mut entry = ProcessEntry32W {
        dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };
    let mut out = Vec::new();
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) } != 0;
    while ok {
        let len = entry
            .sz_exe_file
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.sz_exe_file.len());
        let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]).to_ascii_lowercase();
        if name == "marklore-gate.exe" || name == "marklore.exe" {
            let proc_h = unsafe {
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32_process_id)
            };
            if proc_h != 0 && proc_h != INVALID_HANDLE_VALUE {
                let mut buf = [0u16; 1024];
                let mut cap = buf.len() as u32;
                if unsafe { QueryFullProcessImageNameW(proc_h, 0, buf.as_mut_ptr(), &mut cap) } != 0
                {
                    let exe = String::from_utf16_lossy(&buf[..cap as usize]);
                    out.push((entry.th32_process_id, PathBuf::from(exe)));
                }
                unsafe { CloseHandle(proc_h) };
            }
        }
        ok = unsafe { Process32NextW(snap, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snap) };
    out
}
