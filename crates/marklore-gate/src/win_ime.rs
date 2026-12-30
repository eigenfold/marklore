//! ImmNotifyIME sends WM_IME_COMPOSITION synchronously. Notify from a
//! foreground task outside entity updates and only for the original preedit.

const NI_COMPOSITIONSTR: u32 = 0x0015;
const CPS_COMPLETE: u32 = 1;
const CPS_CANCEL: u32 = 4;
const GCS_COMPSTR: u32 = 8;

#[link(name = "user32")]
unsafe extern "system" { fn GetFocus() -> isize; }
#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetContext(hwnd: isize) -> isize;
    fn ImmReleaseContext(hwnd: isize, himc: isize) -> i32;
    fn ImmGetCompositionStringW(himc: isize, index: u32, buf: *mut core::ffi::c_void, len: u32) -> i32;
    fn ImmNotifyIME(himc: isize, action: u32, index: u32, value: u32) -> i32;
}

#[cfg_attr(all(test, feature = "shot"), derive(Default))]
#[derive(PartialEq)]
pub(crate) struct Composition {
    hwnd: isize,
    himc: isize,
    text: Vec<u16>,
}

impl Composition {
    fn with_current<T>(f: impl FnOnce(Self) -> T) -> Option<T> {
        // SAFETY: Called on the UI thread with the thread's focused window; `himc` is only used when
        // non-zero and released once before return. The second `ImmGetCompositionStringW` passes `text`'s
        // exact byte length `len` (already checked `> 0 && len % 2 == 0`).
        unsafe {
            let hwnd = GetFocus();
            let himc = if hwnd != 0 { ImmGetContext(hwnd) } else { 0 };
            if himc == 0 { return None; }
            let len = ImmGetCompositionStringW(himc, GCS_COMPSTR, core::ptr::null_mut(), 0);
            let result = if len > 0 && len % 2 == 0 {
                let mut text = vec![0u16; len as usize / 2];
                let n = ImmGetCompositionStringW(himc, GCS_COMPSTR, text.as_mut_ptr().cast(), len as u32);
                (n == len).then(|| f(Self { hwnd, himc, text }))
            } else {
                None
            };
            ImmReleaseContext(hwnd, himc);
            result
        }
    }

    pub(crate) fn current() -> Option<Self> {
        Self::with_current(std::convert::identity)
    }

    fn notify(self, command: u32) -> bool {
        // SAFETY: `now.himc` is still held live inside `with_current` (released only after this closure
        // returns) and matches `self`. `ImmNotifyIME` takes no pointers.
        Self::with_current(|now| now == self && unsafe {
            ImmNotifyIME(now.himc, NI_COMPOSITIONSTR, command, 0) != 0
        }).unwrap_or(false)
    }

    pub(crate) fn complete(self) -> bool { self.notify(CPS_COMPLETE) }

    /// Source has committed the preedit locally. Completing it again would
    /// insert a second result at the new caret.
    pub(crate) fn cancel(self) { self.notify(CPS_CANCEL); }
}
