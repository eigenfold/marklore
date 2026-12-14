//! Native Save As dialog for Windows `pre` builds, carrying overwrite
//! confirmation and the approved file identity into `library::save_new_or_existing_note_with_identity`.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use marklore_core::i18n::{t, tf};
use marklore_core::treeops::{self, FileIdentity};

use crate::appshell::SaveOverwriteTracker;

type HResult = i32;

const S_OK: HResult = 0;
const E_NOINTERFACE: HResult = -2147467262; // 0x80004002
const E_POINTER: HResult = -2147467261; // 0x80004003
const E_NOTIMPL: HResult = -2147467263; // 0x80004001
const E_FAIL: HResult = -2147467259; // 0x80004005
const RPC_E_CHANGED_MODE: HResult = -2147417850; // 0x80010106
const HRESULT_CANCELLED: HResult = -2147023673; // HRESULT_FROM_WIN32(ERROR_CANCELLED)

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
const CLSCTX_ALL: u32 = 23;
const FOS_OVERWRITEPROMPT: u32 = 0x0000_0002;
const FOS_PICKFOLDERS: u32 = 0x0000_0020;
const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
const FOS_ALLOWMULTISELECT: u32 = 0x0000_0200;
const FOS_FILEMUSTEXIST: u32 = 0x0000_1000;
const SIGDN_FILESYSPATH: i32 = -2147123200; // 0x80058000
const FDEOR_ACCEPT: u32 = 1;
const FDEOR_REFUSE: u32 = 2;

const MB_YESNO: u32 = 0x0000_0004;
const MB_ICONWARNING: u32 = 0x0000_0030;
const MB_DEFBUTTON2: u32 = 0x0000_0100;
const IDYES: i32 = 6;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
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
const CLSID_FILE_SAVE_DIALOG: Guid =
    guid(0xc0b4_e2f3, 0xba21, 0x4773, [0x8d, 0xba, 0x33, 0x5e, 0xc9, 0x46, 0xeb, 0x8b]);
const IID_IFILE_SAVE_DIALOG: Guid =
    guid(0x84bc_cd23, 0x5fde, 0x4cdb, [0xae, 0xa4, 0xaf, 0x64, 0xb8, 0x3d, 0x78, 0xab]);
const IID_IFILE_DIALOG_EVENTS: Guid =
    guid(0x9735_10db, 0x7d7f, 0x452b, [0x89, 0x75, 0x74, 0xa8, 0x58, 0x28, 0xd3, 0x54]);
const IID_ISHELL_ITEM: Guid =
    guid(0x4382_6d1e, 0xe718, 0x42ee, [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe]);
const IID_IOLE_WINDOW: Guid =
    guid(0x0000_0114, 0x0000, 0x0000, [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
const IID_IUNKNOWN: Guid =
    guid(0x0000_0000, 0x0000, 0x0000, [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);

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
    fn MessageBoxW(
        hwnd: isize,
        lp_text: *const u16,
        lp_caption: *const u16,
        u_type: u32,
    ) -> i32;
}

pub(crate) fn active_window() -> isize {
    unsafe { GetActiveWindow() }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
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
        unsafe {
            let vtbl = *(self.0 as *const *const *const c_void);
            *vtbl.add(slot)
        }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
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
    let mut len = 0usize;
    while unsafe { *pwstr.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(pwstr, len) };
    let path = PathBuf::from(OsString::from_wide(slice));
    unsafe { CoTaskMemFree(pwstr as *mut c_void) };
    Some(path)
}

unsafe fn shell_item_path(item_ptr: *mut c_void) -> Option<PathBuf> {
    if item_ptr.is_null() {
        return None;
    }
    let vtbl = unsafe { *(item_ptr as *const *const *const c_void) };
    let get_display_name: extern "system" fn(*mut c_void, i32, *mut *mut u16) -> HResult =
        unsafe { std::mem::transmute(*vtbl.add(5)) };
    let mut pwstr: *mut u16 = null_mut();
    let hr = get_display_name(item_ptr, SIGDN_FILESYSPATH, &mut pwstr);
    if hr < 0 {
        return None;
    }
    unsafe { pwstr_to_path(pwstr) }
}

unsafe fn dialog_result_path(dialog_ptr: *mut c_void) -> Option<PathBuf> {
    if dialog_ptr.is_null() {
        return None;
    }
    let vtbl = unsafe { *(dialog_ptr as *const *const *const c_void) };
    let get_result: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
        unsafe { std::mem::transmute(*vtbl.add(20)) };
    let mut item = ComPtr::null();
    let hr = get_result(dialog_ptr, item.out_ptr());
    if hr < 0 || item.as_ptr().is_null() {
        return None;
    }
    unsafe { shell_item_path(item.as_ptr()) }
}

unsafe fn dialog_hwnd(dialog_ptr: *mut c_void, fallback: isize) -> isize {
    if dialog_ptr.is_null() {
        return fallback;
    }
    let vtbl = unsafe { *(dialog_ptr as *const *const *const c_void) };
    let qi: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
        unsafe { std::mem::transmute(*vtbl) };
    let mut ole = ComPtr::null();
    if qi(dialog_ptr, &IID_IOLE_WINDOW, ole.out_ptr()) < 0 || ole.as_ptr().is_null() {
        return fallback;
    }
    let get_window: extern "system" fn(*mut c_void, *mut isize) -> HResult =
        unsafe { std::mem::transmute(ole.vtable_slot(3)) };
    let mut hwnd = 0isize;
    if get_window(ole.as_ptr(), &mut hwnd) >= 0 && hwnd != 0 {
        hwnd
    } else {
        fallback
    }
}

#[repr(C)]
struct IFileDialogEventsVtbl {
    query_interface: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    add_ref: extern "system" fn(*mut c_void) -> u32,
    release: extern "system" fn(*mut c_void) -> u32,
    on_file_ok: extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    on_folder_changing: extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
    on_folder_change: extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    on_selection_change: extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    on_share_violation: extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut u32) -> HResult,
    on_type_change: extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    on_overwrite: extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut u32) -> HResult,
}

#[repr(C)]
struct SaveDialogEvents {
    vtbl: *const IFileDialogEventsVtbl,
    refs: AtomicU32,
    owner: isize,
    tracker: Mutex<SaveOverwriteTracker>,
}

static SAVE_EVENTS_VTBL: IFileDialogEventsVtbl = IFileDialogEventsVtbl {
    query_interface: events_qi,
    add_ref: events_add_ref,
    release: events_release,
    on_file_ok: events_on_file_ok,
    on_folder_changing: events_on_folder_changing,
    on_folder_change: events_on_folder_change,
    on_selection_change: events_on_selection_change,
    on_share_violation: events_on_share_violation,
    on_type_change: events_on_type_change,
    on_overwrite: events_on_overwrite,
};

extern "system" fn events_qi(this: *mut c_void, riid: *const Guid, ppv: *mut *mut c_void) -> HResult {
    if ppv.is_null() {
        return E_POINTER;
    }
    if riid.is_null() {
        unsafe { *ppv = null_mut() };
        return E_NOINTERFACE;
    }
    let iid = unsafe { &*riid };
    if *iid == IID_IUNKNOWN || *iid == IID_IFILE_DIALOG_EVENTS {
        events_add_ref(this);
        unsafe { *ppv = this };
        S_OK
    } else {
        unsafe { *ppv = null_mut() };
        E_NOINTERFACE
    }
}

extern "system" fn events_add_ref(this: *mut c_void) -> u32 {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    ev.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn events_release(this: *mut c_void) -> u32 {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    let prev = ev.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        unsafe { drop(Box::from_raw(this as *mut SaveDialogEvents)) };
        0
    } else {
        prev - 1
    }
}

extern "system" fn events_on_file_ok(this: *mut c_void, pfd: *mut c_void) -> HResult {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    if let Some(final_path) = unsafe { dialog_result_path(pfd) } {
        let mut guard = ev.tracker.lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.take_for_accepted_result(&final_path);
        guard.record_prompt_decision(final_path, id.clone(), id, true);
    } else {
        ev.tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    S_OK
}

extern "system" fn events_on_folder_changing(
    _this: *mut c_void,
    _pfd: *mut c_void,
    _psifolder: *mut c_void,
) -> HResult {
    S_OK
}

extern "system" fn events_on_folder_change(this: *mut c_void, _pfd: *mut c_void) -> HResult {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    ev.tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
    S_OK
}

extern "system" fn events_on_selection_change(this: *mut c_void, _pfd: *mut c_void) -> HResult {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    ev.tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
    S_OK
}

extern "system" fn events_on_share_violation(
    _this: *mut c_void,
    _pfd: *mut c_void,
    _psi: *mut c_void,
    _response: *mut u32,
) -> HResult {
    E_NOTIMPL
}

extern "system" fn events_on_type_change(this: *mut c_void, _pfd: *mut c_void) -> HResult {
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    ev.tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
    S_OK
}

extern "system" fn events_on_overwrite(
    this: *mut c_void,
    pfd: *mut c_void,
    psi: *mut c_void,
    response: *mut u32,
) -> HResult {
    if response.is_null() {
        return E_POINTER;
    }
    let ev = unsafe { &*(this as *const SaveDialogEvents) };
    ev.tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let Some(path) = (unsafe { shell_item_path(psi) }) else {
        unsafe { *response = FDEOR_REFUSE };
        return S_OK;
    };
    let before = treeops::file_identity(&path);
    let file_name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let text = wide_z(&tf!("“{file_name}”已存在。\n要替换它吗？", file_name => file_name));
    let caption = wide_z(t("确认另存为"));
    let parent = unsafe { dialog_hwnd(pfd, ev.owner) };
    let answer = unsafe {
        MessageBoxW(
            parent,
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    let accepted = answer == IDYES;
    let after = accepted.then(|| treeops::file_identity(&path)).flatten();
    ev.tracker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_prompt_decision(path, before, after, accepted);
    unsafe { *response = if accepted { FDEOR_ACCEPT } else { FDEOR_REFUSE } };
    S_OK
}

unsafe fn set_dialog_folder(dialog: &ComPtr, directory: &Path) {
    if !directory.as_os_str().is_empty()
        && let Ok(canon) = directory.canonicalize()
    {
        let trimmed = marklore_core::paths::strip_verbatim_path(&canon);
        let wide = path_wide_z(&trimmed);
        let mut item = ComPtr::null();
        let hr_item = unsafe {
            SHCreateItemFromParsingName(wide.as_ptr(), null_mut(), &IID_ISHELL_ITEM, item.out_ptr())
        };
        if hr_item >= 0 && !item.as_ptr().is_null() {
            let set_folder: extern "system" fn(*mut c_void, *mut c_void) -> HResult =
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

    let get_options: extern "system" fn(*mut c_void, *mut u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(10)) };
    let set_options: extern "system" fn(*mut c_void, u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(9)) };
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
        unsafe { set_dialog_folder(&dialog, dir) };
    }

    if let Some(title) = req.title {
        let title_w = wide_z(title);
        let set_title: extern "system" fn(*mut c_void, *const u16) -> HResult =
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
        let set_file_types: extern "system" fn(*mut c_void, u32, *const ComDlgFilterSpec) -> HResult =
            unsafe { std::mem::transmute(dialog.vtable_slot(4)) };
        let _ = set_file_types(dialog.as_ptr(), specs.len() as u32, specs.as_ptr());
        let set_file_type_index: extern "system" fn(*mut c_void, u32) -> HResult =
            unsafe { std::mem::transmute(dialog.vtable_slot(5)) };
        let _ = set_file_type_index(dialog.as_ptr(), 1);
    }

    let show: extern "system" fn(*mut c_void, isize) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(3)) };
    let show_hr = show(dialog.as_ptr(), owner);
    if show_hr < 0 {
        if show_hr == HRESULT_CANCELLED || show_hr == E_FAIL {
            return Ok(None);
        }
        return Err(tf!("打开对话框失败（{}）", format!("0x{:08x}", show_hr as u32)));
    }

    let get_results: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(27)) };
    let mut results = ComPtr::null();
    let hr_res = get_results(dialog.as_ptr(), results.out_ptr());
    if hr_res < 0 || results.as_ptr().is_null() {
        return Ok(None);
    }

    let get_count: extern "system" fn(*mut c_void, *mut u32) -> HResult =
        unsafe { std::mem::transmute(results.vtable_slot(7)) };
    let get_item_at: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult =
        unsafe { std::mem::transmute(results.vtable_slot(8)) };
    let mut count = 0u32;
    if get_count(results.as_ptr(), &mut count) < 0 || count == 0 {
        return Ok(None);
    }
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut item = ComPtr::null();
        if get_item_at(results.as_ptr(), i, item.out_ptr()) >= 0
            && let Some(path) = unsafe { shell_item_path(item.as_ptr()) }
        {
            paths.push(path);
        }
    }
    Ok((!paths.is_empty()).then_some(paths))
}

pub(crate) fn choose(
    owner: isize,
    directory: PathBuf,
    suggested_name: String,
) -> Result<(Option<PathBuf>, Option<FileIdentity>), String> {
    std::thread::spawn(move || choose_on_sta(owner, &directory, &suggested_name))
        .join()
        .map_err(|_| t("保存对话框线程异常").to_string())?
}

fn choose_on_sta(
    owner: isize,
    directory: &Path,
    suggested_name: &str,
) -> Result<(Option<PathBuf>, Option<FileIdentity>), String> {
    let _com = ComGuard::init()?;
    let mut dialog = ComPtr::null();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_FILE_SAVE_DIALOG,
            null_mut(),
            CLSCTX_ALL,
            &IID_IFILE_SAVE_DIALOG,
            dialog.out_ptr(),
        )
    };
    if hr < 0 || dialog.as_ptr().is_null() {
        return Err(tf!("无法打开保存对话框（{}）", format!("0x{:08x}", hr as u32)));
    }

    unsafe { set_dialog_folder(&dialog, directory) };

    let ext = Path::new(suggested_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let (filter_name, filter_spec, default_ext) = match ext.as_deref() {
        Some("md" | "markdown" | "mdown" | "mkd" | "txt") => ("Markdown", "*.md", Some("md")),
        Some("html" | "htm") => ("HTML", "*.html", Some("html")),
        _ => ("All files", "*.*", None),
    };
    let f_name = wide_z(filter_name);
    let f_spec = wide_z(filter_spec);
    let spec = ComDlgFilterSpec { name: f_name.as_ptr(), spec: f_spec.as_ptr() };

    let get_options: extern "system" fn(*mut c_void, *mut u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(10)) };
    let set_options: extern "system" fn(*mut c_void, u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(9)) };
    let mut opts = 0u32;
    if get_options(dialog.as_ptr(), &mut opts) >= 0 {
        let _ = set_options(dialog.as_ptr(), opts | FOS_OVERWRITEPROMPT);
    }

    let set_file_types: extern "system" fn(*mut c_void, u32, *const ComDlgFilterSpec) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(4)) };
    let _ = set_file_types(dialog.as_ptr(), 1, &spec);

    let set_file_type_index: extern "system" fn(*mut c_void, u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(5)) };
    let _ = set_file_type_index(dialog.as_ptr(), 1);

    if let Some(dext) = default_ext {
        let dext_w = wide_z(dext);
        let set_default_ext: extern "system" fn(*mut c_void, *const u16) -> HResult =
            unsafe { std::mem::transmute(dialog.vtable_slot(22)) };
        let _ = set_default_ext(dialog.as_ptr(), dext_w.as_ptr());
    }

    if !suggested_name.is_empty() {
        let sname_w = wide_z(suggested_name);
        let set_file_name: extern "system" fn(*mut c_void, *const u16) -> HResult =
            unsafe { std::mem::transmute(dialog.vtable_slot(15)) };
        let _ = set_file_name(dialog.as_ptr(), sname_w.as_ptr());
    }

    let ev_raw = Box::into_raw(Box::new(SaveDialogEvents {
        vtbl: &SAVE_EVENTS_VTBL,
        refs: AtomicU32::new(1),
        owner,
        tracker: Mutex::new(SaveOverwriteTracker::default()),
    }));
    let _ev_guard = ComPtr(ev_raw as *mut c_void);

    let advise: extern "system" fn(*mut c_void, *mut c_void, *mut u32) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(7)) };
    let mut cookie = 0u32;
    let advised = advise(dialog.as_ptr(), ev_raw as *mut c_void, &mut cookie) >= 0;

    let show: extern "system" fn(*mut c_void, isize) -> HResult =
        unsafe { std::mem::transmute(dialog.vtable_slot(3)) };
    let show_hr = show(dialog.as_ptr(), owner);

    if advised {
        let unadvise: extern "system" fn(*mut c_void, u32) -> HResult =
            unsafe { std::mem::transmute(dialog.vtable_slot(8)) };
        let _ = unadvise(dialog.as_ptr(), cookie);
    }

    if show_hr < 0 {
        unsafe { (&*ev_raw).tracker.lock().unwrap_or_else(|e| e.into_inner()).clear() };
        if show_hr == HRESULT_CANCELLED || show_hr == E_FAIL {
            return Ok((None, None));
        }
        return Err(tf!("保存对话框失败（{}）", format!("0x{:08x}", show_hr as u32)));
    }

    let Some(final_path) = (unsafe { dialog_result_path(dialog.as_ptr()) }) else {
        return Ok((None, None));
    };
    let overwrite_id = unsafe {
        (&*ev_raw)
            .tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_for_accepted_result(&final_path)
    };
    Ok((Some(final_path), overwrite_id))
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
