//! Native Win32 export save dialog (`GetSaveFileNameW`) on a dedicated
//! STA-initialized OS thread with a single-dialog re-entrancy guard.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(windows)]
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use marklore_core::i18n::{t, tf};

#[cfg(windows)]
static SAVE_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
struct DialogOpenGuard {
    flag: &'static AtomicBool,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl DialogOpenGuard {
    fn try_acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self { flag })
    }
}

impl Drop for DialogOpenGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
struct ComStaGuard<U: FnOnce()> {
    uninit: Option<U>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl<U: FnOnce()> ComStaGuard<U> {
    fn init(init_fn: impl FnOnce() -> Result<(), String>, uninit_fn: U) -> Result<Self, String> {
        init_fn()?;
        Ok(Self {
            uninit: Some(uninit_fn),
        })
    }
}

impl<U: FnOnce()> Drop for ComStaGuard<U> {
    fn drop(&mut self) {
        if let Some(uninit) = self.uninit.take() {
            uninit();
        }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
struct StaSlot<T> {
    result: Option<Result<T, String>>,
    waker: Option<Waker>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) struct StaResultFuture<T>(Arc<Mutex<StaSlot<T>>>);

impl<T> Future for StaResultFuture<T> {
    type Output = Result<T, String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(res) = slot.result.take() {
            Poll::Ready(res)
        } else {
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn resolve_slot<T>(slot: &Mutex<StaSlot<T>>, res: Result<T, String>) {
    let waker = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.result = Some(res);
        guard.waker.take()
    };
    if let Some(w) = waker {
        w.wake();
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn run_on_sta_thread_with<T, Init, Uninit, Body>(
    guard_flag: &'static AtomicBool,
    init_sta: Init,
    uninit_sta: Uninit,
    body: Body,
) -> StaResultFuture<Option<T>>
where
    T: Send + 'static,
    Init: FnOnce() -> Result<(), String> + Send + 'static,
    Uninit: FnOnce() + Send + 'static,
    Body: FnOnce() -> Result<Option<T>, String> + Send + 'static,
{
    let Some(dialog_guard) = DialogOpenGuard::try_acquire(guard_flag) else {
        return StaResultFuture(Arc::new(Mutex::new(StaSlot {
            result: Some(Ok(None)),
            waker: None,
        })));
    };
    let slot = Arc::new(Mutex::new(StaSlot {
        result: None,
        waker: None,
    }));
    let bg_slot = slot.clone();
    let spawn_res = std::thread::Builder::new()
        .name("marklore-export-save-dialog".into())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let _com = ComStaGuard::init(init_sta, uninit_sta)?;
                body()
            }));
            drop(dialog_guard);
            let res = match outcome {
                Ok(r) => r,
                Err(_) => Err(t("保存对话框线程异常").to_string()),
            };
            resolve_slot(&bg_slot, res);
        });
    if let Err(err) = spawn_res {
        resolve_slot(&slot, Err(tf!("无法启动保存对话框线程：{}", err)));
    }
    StaResultFuture(slot)
}

#[cfg(windows)]
mod win {
    use std::ffi::{OsString, c_void};
    use std::mem::size_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    use marklore_core::i18n::tf;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct OpenFileName {
        size: u32,
        owner: isize,
        instance: isize,
        filter: *const u16,
        custom_filter: *mut u16,
        custom_filter_capacity: u32,
        filter_index: u32,
        file: *mut u16,
        file_capacity: u32,
        file_title: *mut u16,
        title_capacity: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        extension_offset: u16,
        default_extension: *const u16,
        custom_data: isize,
        hook: *const c_void,
        template_name: *const u16,
        reserved: *mut c_void,
        reserved_count: u32,
        flags_ex: u32,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetSaveFileNameW(dialog: *mut OpenFileName) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetActiveWindow() -> isize;
    }

    pub(super) fn active_window() -> isize {
        // SAFETY: `GetActiveWindow` takes no arguments and returns an HWND or 0.
        unsafe { GetActiveWindow() }
    }

    pub(super) fn co_init_sta() -> Result<(), String> {
        // SAFETY: Called once on a fresh dedicated thread; `pv_reserved` must be null.
        let hr = unsafe {
            CoInitializeEx(
                null_mut(),
                COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
            )
        };
        if hr == 0 || hr == 1 {
            Ok(())
        } else {
            Err(tf!("COM STA 初始化失败（{}）", format!("0x{:08x}", hr as u32)))
        }
    }

    pub(super) fn co_uninit() {
        // SAFETY: Paired with a succeeding `co_init_sta` on the same thread via `ComStaGuard`.
        unsafe { CoUninitialize() };
    }

    pub(super) fn run_save_dialog(
        owner: isize,
        directory: &Path,
        suggested_name: &str,
        title: &str,
        filter_name: &str,
        extension: &str,
    ) -> Result<Option<PathBuf>, String> {
        let filter: Vec<u16> = format!("{filter_name}\0*.{extension}\0\0")
            .encode_utf16()
            .collect();
        let title: Vec<u16> = format!("{title}\0").encode_utf16().collect();
        let extension_w: Vec<u16> = format!("{extension}\0").encode_utf16().collect();
        let directory_w: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
        let mut file: Vec<u16> = suggested_name.encode_utf16().collect();
        file.truncate(32_767);
        file.resize(32_768, 0);
        let mut dialog = OpenFileName {
            size: size_of::<OpenFileName>() as u32,
            owner,
            instance: 0,
            filter: filter.as_ptr(),
            custom_filter: null_mut(),
            custom_filter_capacity: 0,
            filter_index: 1,
            file: file.as_mut_ptr(),
            file_capacity: file.len() as u32,
            file_title: null_mut(),
            title_capacity: 0,
            initial_dir: if directory.as_os_str().is_empty() { null() } else { directory_w.as_ptr() },
            title: title.as_ptr(),
            flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_OVERWRITEPROMPT,
            file_offset: 0,
            extension_offset: 0,
            default_extension: extension_w.as_ptr(),
            custom_data: 0,
            hook: null(),
            template_name: null(),
            reserved: null_mut(),
            reserved_count: 0,
            flags_ex: 0,
        };

        // SAFETY: `dialog` matches `OPENFILENAMEW` with exact `lStructSize`; `filter` is double-NUL-terminated,
        // `title`, `extension_w`, and `directory_w` are NUL-terminated, and `file` holds `file_capacity` `u16`s,
        // all living until `GetSaveFileNameW` returns.
        if unsafe { GetSaveFileNameW(&mut dialog) } != 0 {
            let end = file.iter().position(|&ch| ch == 0).unwrap_or(file.len());
            return Ok(Some(PathBuf::from(OsString::from_wide(&file[..end]))));
        }
        // SAFETY: Called immediately after `GetSaveFileNameW` returned 0 on this thread; takes no pointers.
        match unsafe { CommDlgExtendedError() } {
            0 => Ok(None),
            code => Err(tf!("无法打开导出对话框（{}）", format!("{code:#x}"))),
        }
    }
}

#[cfg(windows)]
pub(super) fn active_window() -> isize {
    win::active_window()
}

#[cfg(windows)]
pub(super) fn choose_async(
    owner: isize,
    directory: PathBuf,
    suggested_name: String,
    title: String,
    filter_name: String,
    extension: String,
) -> StaResultFuture<Option<PathBuf>> {
    run_on_sta_thread_with(&SAVE_DIALOG_OPEN, win::co_init_sta, win::co_uninit, move || {
        win::run_save_dialog(
            owner,
            &directory,
            &suggested_name,
            &title,
            &filter_name,
            &extension,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::ThreadId;

    fn block_on_future<F: Future>(fut: F) -> F::Output {
        struct Notify {
            ready: Mutex<bool>,
            cv: Condvar,
        }
        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                let mut g = self.ready.lock().unwrap();
                *g = true;
                self.cv.notify_all();
            }
        }
        let notify = Arc::new(Notify {
            ready: Mutex::new(false),
            cv: Condvar::new(),
        });
        let waker = Waker::from(notify.clone());
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
                return out;
            }
            let mut g = notify.ready.lock().unwrap();
            while !*g {
                g = notify.cv.wait(g).unwrap();
            }
            *g = false;
        }
    }

    #[test]
    fn sta_runner_runs_on_dedicated_thread_with_balanced_init_and_uninit() {
        static TEST_GUARD: AtomicBool = AtomicBool::new(false);
        let caller_tid = std::thread::current().id();
        let events: Arc<Mutex<Vec<(&'static str, ThreadId)>>> = Arc::new(Mutex::new(Vec::new()));
        let e_init = events.clone();
        let e_body = events.clone();
        let e_uninit = events.clone();

        let fut = run_on_sta_thread_with(
            &TEST_GUARD,
            move || {
                e_init.lock().unwrap().push(("init", std::thread::current().id()));
                Ok(())
            },
            move || {
                e_uninit.lock().unwrap().push(("uninit", std::thread::current().id()));
            },
            move || {
                e_body.lock().unwrap().push(("body", std::thread::current().id()));
                Ok(Some(42usize))
            },
        );
        let res = block_on_future(fut);
        assert_eq!(res, Ok(Some(42)));
        assert!(!TEST_GUARD.load(Ordering::Acquire));

        let log = events.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].0, "init");
        assert_eq!(log[1].0, "body");
        assert_eq!(log[2].0, "uninit");
        assert_ne!(log[0].1, caller_tid);
        assert_eq!(log[0].1, log[1].1);
        assert_eq!(log[1].1, log[2].1);
    }

    #[test]
    fn sta_runner_uninitializes_on_error_and_panic_and_releases_guard() {
        static TEST_GUARD: AtomicBool = AtomicBool::new(false);
        let uninit_count = Arc::new(AtomicUsize::new(0));

        // Error inside body still runs uninit and releases guard.
        let uc1 = uninit_count.clone();
        let err_res: Result<Option<()>, String> = block_on_future(run_on_sta_thread_with(
            &TEST_GUARD,
            || Ok(()),
            move || {
                uc1.fetch_add(1, Ordering::SeqCst);
            },
            || Err("dialog failed".to_string()),
        ));
        assert_eq!(err_res, Err("dialog failed".to_string()));
        assert_eq!(uninit_count.load(Ordering::SeqCst), 1);
        assert!(!TEST_GUARD.load(Ordering::Acquire));

        // Panic inside body still runs uninit via Drop and releases guard.
        let uc2 = uninit_count.clone();
        let panic_res: Result<Option<()>, String> = block_on_future(run_on_sta_thread_with(
            &TEST_GUARD,
            || Ok(()),
            move || {
                uc2.fetch_add(1, Ordering::SeqCst);
            },
            || -> Result<Option<()>, String> { panic!("boom") },
        ));
        assert!(panic_res.is_err());
        assert_eq!(uninit_count.load(Ordering::SeqCst), 2);
        assert!(!TEST_GUARD.load(Ordering::Acquire));

        // Init failure neither runs body nor uninit, and still releases guard.
        let uc3 = uninit_count.clone();
        let body_ran = Arc::new(AtomicBool::new(false));
        let br = body_ran.clone();
        let init_err: Result<Option<()>, String> = block_on_future(run_on_sta_thread_with(
            &TEST_GUARD,
            || Err("rpc changed mode".to_string()),
            move || {
                uc3.fetch_add(1, Ordering::SeqCst);
            },
            move || {
                br.store(true, Ordering::SeqCst);
                Ok(None)
            },
        ));
        assert_eq!(init_err, Err("rpc changed mode".to_string()));
        assert!(!body_ran.load(Ordering::SeqCst));
        assert_eq!(uninit_count.load(Ordering::SeqCst), 2);
        assert!(!TEST_GUARD.load(Ordering::Acquire));
    }

    #[test]
    fn sta_runner_drops_second_concurrent_dialog_without_blocking() {
        static TEST_GUARD: AtomicBool = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));

        let c1 = calls.clone();
        let fut1 = run_on_sta_thread_with(
            &TEST_GUARD,
            || Ok(()),
            || {},
            move || {
                c1.fetch_add(1, Ordering::SeqCst);
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(Some("first"))
            },
        );
        entered_rx.recv().unwrap();

        let c2 = calls.clone();
        let fut2 = run_on_sta_thread_with(
            &TEST_GUARD,
            || Ok(()),
            || {},
            move || {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(Some("second"))
            },
        );
        assert_eq!(block_on_future(fut2), Ok(None));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        release_tx.send(()).unwrap();
        assert_eq!(block_on_future(fut1), Ok(Some("first")));
        assert!(!TEST_GUARD.load(Ordering::Acquire));

        let c3 = calls.clone();
        let fut3 = run_on_sta_thread_with(
            &TEST_GUARD,
            || Ok(()),
            || {},
            move || {
                c3.fetch_add(1, Ordering::SeqCst);
                Ok(Some("third"))
            },
        );
        assert_eq!(block_on_future(fut3), Ok(Some("third")));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
