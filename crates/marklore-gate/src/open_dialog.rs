//! Native Open File and Folder dialog for Windows.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

use marklore_core::i18n::{t, tf};

type HResult = i32;

const E_FAIL: HResult = -2147467259; // 0x80004005
const RPC_E_CHANGED_MODE: HResult = -2147417850; // 0x80010106
const HRESULT_CANCELLED: HResult = -2147023673; // HRESULT_FROM_WIN32(ERROR_CANCELLED)

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
const CLSCTX_ALL: u32 = 23;
const FOS_PICKFOLDERS: u32 = 0x0000_0020;
const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
const FOS_ALLOWMULTISELECT: u32 = 0x0000_0200;
const FOS_FILEMUSTEXIST: u32 = 0x0000_1000;
const SIGDN_FILESYSPATH: i32 = -2147123200; // 0x80058000

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
    Guid { data1, data2, data3, data4 }
}

const CLSID_FILE_OPEN_DIALOG: Guid =
    guid(0xdc1c_5a9c, 0xe88a, 0x4dde, [0xa5, 0xa1, 0x60, 0xf8, 0x2a, 0x20, 0xae, 0xf7]);
const IID_IFILE_OPEN_DIALOG: Guid =
    guid(0xd57c_7288, 0xd4ad, 0x4768, [0xbe, 0x02, 0x9d, 0x96, 0x95, 0x32, 0xd9, 0x60]);
const IID_ISHELL_ITEM: Guid =
    guid(0x4382_6d1e, 0xe718, 0x42ee, [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe]);

#[repr(C)]
struct ComDlgFilterSpec {
    name: *const u16,
    spec: *const u16,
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
    fn CoTaskMemFree(pv: *mut c_void);
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHCreateItemFromParsingName(
        psz_path: *const u16,
        pbc: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetActiveWindow() -> isize;
}

pub(crate) fn active_window() -> isize {
    // SAFETY: `GetActiveWindow` takes no arguments and returns an HWND or 0.
    unsafe { GetActiveWindow() }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: Called once on a dedicated STA thread; `pv_reserved` must be null.
        let hr = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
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
            unsafe { CoUninitialize() };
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

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn path_wide_z(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

unsafe fn pwstr_to_path(pwstr: *mut u16) -> Option<PathBuf> {
    if pwstr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `pwstr` is a NUL-terminated UTF-16 string allocated with `CoTaskMemAlloc`
    // and remains valid until `CoTaskMemFree` below.
    let slice = unsafe {
        let mut len = 0usize;
        while *pwstr.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(pwstr, len)
    };
    let path = PathBuf::from(OsString::from_wide(slice));
    // SAFETY: `pwstr` is non-null, allocated by `CoTaskMemAlloc`, and `slice` is no longer used.
    unsafe { CoTaskMemFree(pwstr as *mut c_void) };
    Some(path)
}

unsafe fn shell_item_path(item_ptr: *mut c_void) -> Option<PathBuf> {
    if item_ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `item_ptr` is a live `IShellItem`; `GetDisplayName` is vtable slot 5.
    let get_display_name: extern "system" fn(*mut c_void, i32, *mut *mut u16) -> HResult = unsafe {
        let vtbl = *(item_ptr as *const *const *const c_void);
        std::mem::transmute(*vtbl.add(5))
    };
    let mut pwstr: *mut u16 = null_mut();
    let hr = get_display_name(item_ptr, SIGDN_FILESYSPATH, &mut pwstr);
    if hr < 0 {
        return None;
    }
    // SAFETY: `GetDisplayName` succeeded and allocated `pwstr` via `CoTaskMemAlloc` as NUL-terminated UTF-16.
    unsafe { pwstr_to_path(pwstr) }
}

unsafe fn set_dialog_folder(dialog: &ComPtr, directory: &Path) {
    if !directory.as_os_str().is_empty()
        && let Ok(canon) = directory.canonicalize()
    {
        let trimmed = marklore_core::paths::strip_verbatim_path(&canon);
        let wide = path_wide_z(&trimmed);
        let mut item = ComPtr::null();
        // SAFETY: `wide` is NUL-terminated UTF-16 outliving the call; `IID_ISHELL_ITEM` matches `item.out_ptr()`.
        let hr_item = unsafe {
            SHCreateItemFromParsingName(wide.as_ptr(), null_mut(), &IID_ISHELL_ITEM, item.out_ptr())
        };
        if hr_item >= 0 && !item.as_ptr().is_null() {
            let set_folder: extern "system" fn(*mut c_void, *mut c_void) -> HResult =
                // SAFETY: Caller guarantees `dialog` is a live `IFileOpenDialog`; `SetFolder` is vtable slot 12.
                unsafe { std::mem::transmute(dialog.vtable_slot(12)) };
            let _ = set_folder(dialog.as_ptr(), item.as_ptr());
        }
    }
}

static OPEN_DIALOG_ACTIVE: AtomicBool = AtomicBool::new(false);

struct OpenDialogGuard;

impl OpenDialogGuard {
    fn try_acquire() -> Option<Self> {
        OPEN_DIALOG_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for OpenDialogGuard {
    fn drop(&mut self) {
        OPEN_DIALOG_ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(feature = "shot")]
pub(crate) fn test_open_dialog_reentrancy_guard() -> Result<(), String> {
    let guard = OpenDialogGuard::try_acquire()
        .ok_or_else(|| "open dialog guard already active".to_string())?;
    let second = choose_open(
        0,
        crate::pickers::OpenDialogRequest {
            kind: crate::pickers::OpenDialogKind::OpenFiles,
            directories: false,
            multiple: true,
            title: None,
            start_folder: None,
            filters: Vec::new(),
        },
    );
    drop(guard);
    if !matches!(second, Ok(None)) {
        return Err(format!("expected Ok(None) while guarded, got {second:?}"));
    }
    let reacquired = OpenDialogGuard::try_acquire()
        .ok_or_else(|| "open dialog guard did not release on drop".to_string())?;
    drop(reacquired);
    Ok(())
}

pub(crate) fn choose_open(
    owner: isize,
    req: crate::pickers::OpenDialogRequest,
) -> Result<Option<Vec<PathBuf>>, String> {
    let Some(_guard) = OpenDialogGuard::try_acquire() else {
        return Ok(None);
    };
    assert!(!cfg!(test), "a test opened the system file dialog: {:?}", req.kind);
    std::thread::spawn(move || choose_open_on_sta(owner, &req))
        .join()
        .map_err(|_| t("打开对话框线程异常").to_string())?
}

fn choose_open_on_sta(
    owner: isize,
    req: &crate::pickers::OpenDialogRequest,
) -> Result<Option<Vec<PathBuf>>, String> {
    let _com = ComGuard::init()?;
    let mut dialog = ComPtr::null();
    // SAFETY: COM is initialized on this STA thread; `CLSID_FILE_OPEN_DIALOG` and `IID_IFILE_OPEN_DIALOG`
    // match the `IFileOpenDialog` interface stored in `dialog`.
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_FILE_OPEN_DIALOG,
            null_mut(),
            CLSCTX_ALL,
            &IID_IFILE_OPEN_DIALOG,
            dialog.out_ptr(),
        )
    };
    if hr < 0 || dialog.as_ptr().is_null() {
        return Err(tf!("无法打开文件对话框（{}）", format!("0x{:08x}", hr as u32)));
    }

    let (get_options, set_options): (
        extern "system" fn(*mut c_void, *mut u32) -> HResult,
        extern "system" fn(*mut c_void, u32) -> HResult,
    // SAFETY: `dialog` is a live `IFileOpenDialog`; `SetOptions` is slot 9 and `GetOptions` is slot 10.
    ) = unsafe {
        (
            std::mem::transmute(dialog.vtable_slot(10)),
            std::mem::transmute(dialog.vtable_slot(9)),
        )
    };
    let mut opts = 0u32;
    if get_options(dialog.as_ptr(), &mut opts) >= 0 {
        let mut flags = opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST;
        if req.multiple {
            flags |= FOS_ALLOWMULTISELECT;
        }
        if req.directories {
            flags |= FOS_PICKFOLDERS;
        }
        let _ = set_options(dialog.as_ptr(), flags);
    }

    if let Some(dir) = req.start_folder.as_deref() {
        // SAFETY: `dialog` is a live `IFileOpenDialog`.
        unsafe { set_dialog_folder(&dialog, dir) };
    }

    if let Some(title) = req.title {
        let title_w = wide_z(title);
        let set_title: extern "system" fn(*mut c_void, *const u16) -> HResult =
            // SAFETY: `dialog` is a live `IFileOpenDialog`; `SetTitle` is slot 17 and `title_w` is NUL-terminated.
            unsafe { std::mem::transmute(dialog.vtable_slot(17)) };
        let _ = set_title(dialog.as_ptr(), title_w.as_ptr());
    }

    // Keep wide buffers alive until after SetFileTypes returns (and Show completes).
    let wide_pairs: Vec<(Vec<u16>, Vec<u16>)> = if !req.directories {
        req.filters
            .iter()
            .map(|f| (wide_z(f.name), wide_z(&f.win_spec())))
            .collect()
    } else {
        Vec::new()
    };
    let specs: Vec<ComDlgFilterSpec> = wide_pairs
        .iter()
        .map(|(name, spec)| ComDlgFilterSpec {
            name: name.as_ptr(),
            spec: spec.as_ptr(),
        })
        .collect();
    if !specs.is_empty() {
        let (set_file_types, set_file_type_index): (
            extern "system" fn(*mut c_void, u32, *const ComDlgFilterSpec) -> HResult,
            extern "system" fn(*mut c_void, u32) -> HResult,
        // SAFETY: `dialog` is a live `IFileOpenDialog`; `SetFileTypes` is slot 4 and `SetFileTypeIndex` is slot 5.
        ) = unsafe {
            (
                std::mem::transmute(dialog.vtable_slot(4)),
                std::mem::transmute(dialog.vtable_slot(5)),
            )
        };
        let _ = set_file_types(dialog.as_ptr(), specs.len() as u32, specs.as_ptr());
        let _ = set_file_type_index(dialog.as_ptr(), 1);
    }

    let show: extern "system" fn(*mut c_void, isize) -> HResult =
        // SAFETY: `dialog` is a live `IFileOpenDialog`; `IModalWindow::Show` is slot 3.
        unsafe { std::mem::transmute(dialog.vtable_slot(3)) };
    let show_hr = show(dialog.as_ptr(), owner);
    if show_hr < 0 {
        if show_hr == HRESULT_CANCELLED || show_hr == E_FAIL {
            return Ok(None);
        }
        return Err(tf!("打开对话框失败（{}）", format!("0x{:08x}", show_hr as u32)));
    }

    let get_results: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
        // SAFETY: `dialog` is a live `IFileOpenDialog`; `GetResults` is slot 27 and returns an owned `IShellItemArray`.
        unsafe { std::mem::transmute(dialog.vtable_slot(27)) };
    let mut results = ComPtr::null();
    let hr_res = get_results(dialog.as_ptr(), results.out_ptr());
    if hr_res < 0 || results.as_ptr().is_null() {
        return Ok(None);
    }

    let (get_count, get_item_at): (
        extern "system" fn(*mut c_void, *mut u32) -> HResult,
        extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    // SAFETY: `results` is a live `IShellItemArray`; `GetCount` is slot 7 and `GetItemAt` is slot 8.
    ) = unsafe {
        (
            std::mem::transmute(results.vtable_slot(7)),
            std::mem::transmute(results.vtable_slot(8)),
        )
    };
    let mut count = 0u32;
    if get_count(results.as_ptr(), &mut count) < 0 || count == 0 {
        return Ok(None);
    }
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut item = ComPtr::null();
        if get_item_at(results.as_ptr(), i, item.out_ptr()) >= 0 {
            // SAFETY: `GetItemAt` succeeded and populated `item` with a live owned `IShellItem`.
            if let Some(path) = unsafe { shell_item_path(item.as_ptr()) } {
                paths.push(path);
            }
        }
    }
    Ok((!paths.is_empty()).then_some(paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_dialog_guard_blocks_reentrancy_and_releases_on_drop() {
        let guard = OpenDialogGuard::try_acquire().expect("initial guard");
        let second = choose_open(
            0,
            crate::pickers::OpenDialogRequest {
                kind: crate::pickers::OpenDialogKind::OpenFiles,
                directories: false,
                multiple: true,
                title: None,
                start_folder: None,
                filters: Vec::new(),
            },
        );
        assert!(matches!(second, Ok(None)));
        drop(guard);
        assert!(OpenDialogGuard::try_acquire().is_some());
    }
}
