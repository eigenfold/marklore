//! The processes of one background run. On Windows they share a job object, so
//! that ending the run also ends what a batch wrapper such as `claude.cmd` started.

use std::{
    io,
    process::{Child, Command, ExitStatus},
};

pub struct RunProcess {
    child: Child,
    /// Closing the last handle ends every process still in the job, also when
    /// the program itself is gone.
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl RunProcess {
    #[cfg(not(windows))]
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self { child: command.spawn()? })
    }

    #[cfg(windows)]
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;
        if let Some(job) = job::new() {
            // Suspended, so that nothing it starts can be outside the job.
            command.creation_flags(job::CREATE_NO_WINDOW | job::CREATE_SUSPENDED);
            let mut child = command.spawn()?;
            if job::add(&job, &child) && job::resume(child.id()) {
                return Ok(Self { child, job: Some(job) });
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        command.creation_flags(job::CREATE_NO_WINDOW);
        Ok(Self { child: command.spawn()?, job: None })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Ends the run's processes and waits until they are gone.
    pub fn end(mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job::end(job);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
mod job {
    use std::{
        ffi::c_void,
        mem::{size_of, zeroed},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        process::Child,
        ptr::{null, null_mut},
        thread,
        time::{Duration, Instant},
    };

    pub const CREATE_SUSPENDED: u32 = 0x0000_0004;
    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const JOB_BASIC_ACCOUNTING: u32 = 1;
    const JOB_EXTENDED_LIMIT: u32 = 9;
    const JOB_KILL_ON_CLOSE: u32 = 0x0000_2000;
    const SNAPSHOT_THREADS: u32 = 0x0000_0004;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;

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

    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        thread_id: u32,
        process_id: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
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
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> RawHandle;
        fn Thread32First(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, thread_id: u32) -> RawHandle;
        fn ResumeThread(thread: RawHandle) -> u32;
    }

    pub fn new() -> Option<OwnedHandle> {
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return None;
        }
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits: JobLimits = unsafe { zeroed() };
        limits.basic.flags = JOB_KILL_ON_CLOSE;
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(), JOB_EXTENDED_LIMIT, (&limits as *const JobLimits).cast(),
                size_of::<JobLimits>() as u32,
            )
        };
        (set != 0).then_some(job)
    }

    pub fn add(job: &OwnedHandle, child: &Child) -> bool {
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0 }
    }

    /// Starts a process created suspended. `Child` keeps no handle of its
    /// first thread, so the thread is looked up.
    pub fn resume(process_id: u32) -> bool {
        let snapshot = unsafe { CreateToolhelp32Snapshot(SNAPSHOT_THREADS, 0) };
        // A failed snapshot is INVALID_HANDLE_VALUE, not null.
        if snapshot as isize == -1 {
            return false;
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry: ThreadEntry = unsafe { zeroed() };
        entry.size = size_of::<ThreadEntry>() as u32;
        let mut resumed = false;
        let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
        while more {
            if entry.process_id == process_id {
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.thread_id) };
                if !thread.is_null() {
                    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                    resumed |= unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX;
                }
            }
            more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
        }
        resumed
    }

    /// Ends every process of the job; the run's folder can be removed once
    /// they are gone.
    pub fn end(job: &OwnedHandle) {
        let job = job.as_raw_handle();
        if unsafe { TerminateJobObject(job, 1) } == 0 {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let mut accounting: JobAccounting = unsafe { zeroed() };
            let read = unsafe {
                QueryInformationJobObject(
                    job, JOB_BASIC_ACCOUNTING, (&mut accounting as *mut JobAccounting).cast(),
                    size_of::<JobAccounting>() as u32, null_mut(),
                )
            };
            if read == 0 || accounting.active_processes == 0 {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
