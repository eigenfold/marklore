//! Notification-area icon attached to the single GPUI window on Windows.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;

use marklore_core::i18n::t;

type Hwnd = isize;
type Menu = isize;
type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

const GPUI_CLASS: &str = "GpuiFast::Window";
const CALLBACK: u32 = 0x8000 + 14; // WM_APP + 14
const ICON_ID: u32 = 1;
const APP_ICON_RESOURCE_ID: usize = 1;
const IDI_APPLICATION: usize = 32512;
const IMAGE_ICON: u32 = 1;
const LR_DEFAULTSIZE: u32 = 0x0040;
const LR_SHARED: u32 = 0x8000;
const SM_CXSMICON: i32 = 49;
const SM_CYSMICON: i32 = 50;
pub(super) const SETTINGS_MENU_LABEL: &str = "系统与更新设置…"; // i18n-key
const WM_NCDESTROY: u32 = 0x0082;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;
const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE_ICON_TIP: u32 = 0x7;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Show,
    Hide,
    ToggleClose,
    ToggleStartup,
    Settings,
    Quit,
}

#[repr(C)]
struct IconData {
    size: u32,
    window: Hwnd,
    id: u32,
    flags: u32,
    callback: u32,
    icon: isize,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    version_or_timeout: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u32; 4],
    balloon_icon: isize,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(module_name: *const u16) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumThreadWindows(thread: u32, callback: unsafe extern "system" fn(Hwnd, isize) -> i32, data: isize) -> i32;
    fn GetClassNameW(window: Hwnd, name: *mut u16, capacity: i32) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn LoadIconW(instance: isize, name: *const u16) -> isize;
    fn LoadImageW(instance: isize, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn ShowWindowAsync(window: Hwnd, command: i32) -> i32;
    fn IsIconic(window: Hwnd) -> i32;
    fn SetForegroundWindow(window: Hwnd) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn CreatePopupMenu() -> Menu;
    fn AppendMenuW(menu: Menu, flags: u32, item: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(menu: Menu, flags: u32, x: i32, y: i32, reserved: i32, window: Hwnd, rect: *const c_void) -> i32;
    fn DestroyMenu(menu: Menu) -> i32;
    fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
}

#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(window: Hwnd, callback: SubclassProc, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(window: Hwnd, callback: SubclassProc, id: usize) -> i32;
    fn DefSubclassProc(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *const IconData) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn gpui_window() -> Option<Hwnd> {
    unsafe extern "system" fn find(window: Hwnd, data: isize) -> i32 {
        let mut class = [0u16; 32];
        // SAFETY: `class` holds `class.len()` (32) writable `u16` elements for the call.
        let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
        if len > 0 && class[..len as usize].iter().copied().eq(GPUI_CLASS.encode_utf16()) {
            // SAFETY: `gpui_window` passes `&mut window as *mut Hwnd` as `data`, which stays live for `EnumThreadWindows`.
            unsafe { *(data as *mut Hwnd) = window };
            return 0;
        }
        1
    }

    // Attach at startup on GPUI's UI thread, when its sole editor window has
    // been created. GPUI's hidden platform window has a different class.
    let mut window = 0;
    // SAFETY: `GetCurrentThreadId` takes no pointers; `find` matches the callback ABI and `window` outlives the call.
    unsafe { EnumThreadWindows(GetCurrentThreadId(), find, (&mut window as *mut Hwnd) as isize) };
    (window != 0).then_some(window)
}

pub(super) fn show_gpui_window() {
    if let Some(window) = gpui_window() {
        show_window(window);
    }
}

fn show_window(window: Hwnd) {
    // SAFETY: Called with an HWND from `gpui_window` or `Tray`; `IsIconic` and `ShowWindowAsync` take no pointers.
    unsafe {
        let command = if IsIconic(window) != 0 { 9 } else { 5 }; // SW_RESTORE or SW_SHOW
        ShowWindowAsync(window, command);
    }
}

struct State {
    icon: IconData,
    taskbar_created: u32,
    attached: Cell<bool>,
    added: Cell<bool>,
    close_checked: Cell<bool>,
    login_checked: Cell<bool>,
    action: Box<dyn Fn(Action)>,
}

impl State {
    fn add_icon(&self) {
        // SAFETY: `self.icon` is a `#[repr(C)]` `NOTIFYICONDATAW` with `size == size_of::<IconData>()`
        // and NUL-terminated fixed arrays, staying alive for the synchronous call.
        self.added.set(unsafe { Shell_NotifyIconW(NIM_ADD, &self.icon) } != 0);
    }

    fn detach(&self) {
        if self.attached.replace(false) {
            // SAFETY: `self.icon` is valid for `NIM_DELETE`; `dispatch` and `ICON_ID` match `SetWindowSubclass`.
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &self.icon);
                RemoveWindowSubclass(self.icon.window, dispatch, ICON_ID as usize);
            }
            self.added.set(false);
        }
    }

    fn menu(&self) -> Option<Action> {
        let hwnd = self.icon.window;
        let mut point = Point { x: 0, y: 0 };
        // SAFETY: `&mut point` is a valid stack `POINT`.
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        // SAFETY: `CreatePopupMenu` takes no pointers and returns a menu handle or 0.
        let menu = unsafe { CreatePopupMenu() };
        if menu == 0 {
            return None;
        }
        let check = |on| if on { 0x0008 } else { 0 }; // MF_CHECKED
        for (flags, id, label) in [
            (0, 1, t("打开 Marklore")),
            (0, 2, t("隐藏到托盘")),
            (0x0800, 0, ""),
            (check(self.close_checked.get()), 3, t("关闭窗口后留在后台")),
            (check(self.login_checked.get()), 4, t("开机启动")),
            (0, 5, t(SETTINGS_MENU_LABEL)),
            (0x0800, 0, ""),
            (0, 6, t("退出 Marklore")),
        ] {
            // SAFETY: `menu` is live; `wide(label)` stays alive for the synchronous `AppendMenuW` call.
            unsafe { AppendMenuW(menu, flags, id, wide(label).as_ptr()) };
        }
        // SAFETY: `menu` is a live popup menu owned by this function and destroyed once after `TrackPopupMenu`;
        // `rect` is null.
        let chosen = unsafe {
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(menu, 0x0100 | 0x0080 | 0x0002, point.x, point.y, 0, hwnd, std::ptr::null());
            // A posted WM_NULL makes the popup dismiss on the next outside click.
            PostMessageW(hwnd, 0, 0, 0);
            DestroyMenu(menu);
            chosen
        };
        match chosen {
            1 => Some(Action::Show),
            2 => Some(Action::Hide),
            3 => Some(Action::ToggleClose),
            4 => Some(Action::ToggleStartup),
            5 => Some(Action::Settings),
            6 => Some(Action::Quit),
            _ => None,
        }
    }
}

unsafe extern "system" fn dispatch(
    window: Hwnd, message: u32, wparam: usize, lparam: isize, _: usize, data: usize,
) -> isize {
    // Keep the callback state alive across TrackPopupMenu's nested message
    // loop, where the editor window could be destroyed.
    let ptr = data as *const State;
    // SAFETY: `dispatch` only runs on the UI thread while `Tray`'s `Rc<State>` is alive and the subclass
    // is attached (detached on `WM_NCDESTROY` and `Tray::drop`). Incrementing before `from_raw` keeps the
    // refcount balanced across `TrackPopupMenu`'s nested message loop.
    let state = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    if message == WM_NCDESTROY {
        state.detach();
    } else if message != 0 && message == state.taskbar_created {
        state.add_icon();
    } else if message == CALLBACK && wparam == ICON_ID as usize {
        let action = match lparam as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => Some(Action::Show),
            WM_RBUTTONUP => state.menu(),
            _ => None,
        };
        if let Some(action) = action.filter(|_| state.attached.get()) {
            (state.action)(action);
        }
        return 0;
    }
    // SAFETY: Forwards unhandled subclass messages with the original window and parameters to `DefSubclassProc`.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

pub(super) fn load_tray_icon() -> isize {
    // SAFETY: Null module name returns this executable's HMODULE without taking pointers.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    if module != 0 {
        // SAFETY: `GetSystemMetrics` takes only integer metric indices.
        let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
        if cx > 0 && cy > 0 {
            // SAFETY: `APP_ICON_RESOURCE_ID` is an integer resource ID (`MAKEINTRESOURCEW(1)`), not a pointer.
            let icon = unsafe {
                LoadImageW(
                    module,
                    APP_ICON_RESOURCE_ID as *const u16,
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_SHARED,
                )
            };
            if icon != 0 {
                return icon;
            }
        }
        // SAFETY: `APP_ICON_RESOURCE_ID` is an integer resource ID (`MAKEINTRESOURCEW(1)`), not a pointer.
        let icon = unsafe {
            LoadImageW(
                module,
                APP_ICON_RESOURCE_ID as *const u16,
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        };
        if icon != 0 {
            return icon;
        }
    }
    // SAFETY: `IDI_APPLICATION` is a standard system integer resource ID, not a pointer.
    unsafe { LoadIconW(0, IDI_APPLICATION as *const u16) }
}

#[cfg(feature = "shot")]
pub(super) fn tray_icon_info() -> Result<String, String> {
    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: isize,
        hbm_color: isize,
    }
    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetIconInfo(icon: isize, info: *mut IconInfo) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetObjectW(h: isize, size: i32, out: *mut Bitmap) -> i32;
        fn DeleteObject(h: isize) -> i32;
    }

    let icon = load_tray_icon();
    // SAFETY: `IDI_APPLICATION` is a standard system integer resource ID, not a pointer.
    let default_app = unsafe { LoadIconW(0, IDI_APPLICATION as *const u16) };
    if icon == 0 || icon == default_app {
        return Err(format!("missing or default tray icon (icon={icon:#x})"));
    }
    let mut info = IconInfo {
        f_icon: 0,
        x_hotspot: 0,
        y_hotspot: 0,
        hbm_mask: 0,
        hbm_color: 0,
    };
    // SAFETY: `icon` is a non-zero HICON from `load_tray_icon`; `&mut info` is a valid stack `ICONINFO`.
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return Err(format!("GetIconInfo failed for tray icon {icon:#x}"));
    }
    let hbm = if info.hbm_color != 0 { info.hbm_color } else { info.hbm_mask };
    let mut bmp = Bitmap {
        bm_type: 0,
        bm_width: 0,
        bm_height: 0,
        bm_width_bytes: 0,
        bm_planes: 0,
        bm_bits_pixel: 0,
        bm_bits: std::ptr::null_mut(),
    };
    let obj_bytes = if hbm != 0 {
        // SAFETY: `hbm` is a live HBITMAP owned by `info`; `bmp` matches `BITMAP` with exact byte size.
        unsafe { GetObjectW(hbm, size_of::<Bitmap>() as i32, &mut bmp) }
    } else {
        0
    };
    // SAFETY: `GetIconInfo` returned new HBITMAP handles in `info`; each non-zero handle is deleted once here.
    unsafe {
        if info.hbm_color != 0 {
            DeleteObject(info.hbm_color);
        }
        if info.hbm_mask != 0 {
            DeleteObject(info.hbm_mask);
        }
    }
    if info.f_icon == 0 || obj_bytes == 0 || bmp.bm_width <= 0 || bmp.bm_height <= 0 {
        return Err(format!(
            "invalid tray icon bitmap (f_icon={} obj_bytes={obj_bytes} {}x{})",
            info.f_icon, bmp.bm_width, bmp.bm_height
        ));
    }
    Ok(format!(
        "icon={icon:#x} bitmap={}x{} bpp={}",
        bmp.bm_width, bmp.bm_height, bmp.bm_bits_pixel
    ))
}

pub(super) struct Tray(Rc<State>);

impl Tray {
    pub(super) fn new(action: impl Fn(Action) + 'static) -> Option<Self> {
        let window = gpui_window()?;
        let mut icon = IconData {
            size: size_of::<IconData>() as u32,
            window,
            id: ICON_ID,
            flags: NIF_MESSAGE_ICON_TIP,
            callback: CALLBACK,
            icon: load_tray_icon(),
            tip: [0; 128],
            state: 0,
            state_mask: 0,
            info: [0; 256],
            version_or_timeout: 0,
            info_title: [0; 64],
            info_flags: 0,
            guid: [0; 4],
            balloon_icon: 0,
        };
        for (slot, ch) in icon.tip.iter_mut().zip("Marklore".encode_utf16()) {
            *slot = ch;
        }
        let state = Rc::new(State {
            icon,
            // SAFETY: `wide("TaskbarCreated")` is a NUL-terminated UTF-16 buffer outliving the call.
            taskbar_created: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
            attached: Cell::new(false),
            added: Cell::new(false),
            close_checked: Cell::new(false),
            login_checked: Cell::new(false),
            action: Box::new(action),
        });
        // SAFETY: `window` is the UI thread's GPUI HWND; `dispatch` matches `SUBCLASSPROC`, and `Tray::drop`
        // detaches the subclass before releasing `state` (which also handles `WM_NCDESTROY`).
        if unsafe { SetWindowSubclass(window, dispatch, ICON_ID as usize, Rc::as_ptr(&state) as usize) } == 0 {
            return None;
        }
        state.attached.set(true);
        state.add_icon();
        Some(Self(state))
    }

    pub(super) fn available(&self) -> bool {
        self.0.added.get()
    }

    pub(super) fn hide(&self) -> bool {
        // SAFETY: `self.0.icon.window` is a valid HWND from `gpui_window`; `ShowWindowAsync` takes no pointers.
        (unsafe { ShowWindowAsync(self.0.icon.window, 0) }) != 0 // SW_HIDE
    }

    pub(super) fn show(&self) {
        show_window(self.0.icon.window);
    }

    pub(super) fn set_close_checked(&self, checked: bool) {
        self.0.close_checked.set(checked);
    }

    pub(super) fn set_login_checked(&self, checked: bool) {
        self.0.login_checked.set(checked);
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.0.detach();
    }
}
