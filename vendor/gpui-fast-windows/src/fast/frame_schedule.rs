// Modified by Longbridge for gpui-fast.
//! Demand-driven Windows frames, including idle device recovery and manipulation tails.

use super::device_wake::DeviceWake;
use crate::direct_manipulation::DirectManipulationHandler;
use crate::{DrawCoordinator, WindowsWindow, WindowsWindowInner};
use gpui::{DispatchEventResult, PlatformInput};
use gpui_util::ResultExt;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D11::ID3D11Device,
        DirectManipulation::{DIRECTMANIPULATION_INERTIA, DIRECTMANIPULATION_RUNNING},
        Gdi::ValidateRect,
    },
    UI::WindowsAndMessaging::IsWindow,
};

/// How long a touchpad contact keeps Direct Manipulation updating before its gesture starts.
const CONTACT_POLL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct FrameWake {
    pending: parking_lot::Mutex<bool>,
    changed: parking_lot::Condvar,
    in_flight: AtomicBool,
    /// When a frame in flight last asked for another, or a hidden window's request was dropped.
    /// Neither need present, so the last present alone would leave such requests unpaced.
    #[cfg(feature = "d3d11")]
    last_unpresented_qpc: std::sync::atomic::AtomicI64,
}

impl FrameWake {
    pub(crate) fn request(&self) {
        *self.pending.lock() = true;
        // A replacement GPU thread may start before the previous one exits.
        self.changed.notify_all();
    }

    pub(crate) fn mark_in_flight(&self) {
        self.in_flight.store(true, Ordering::Release);
    }

    pub(crate) fn clear_in_flight(&self) {
        self.in_flight.store(false, Ordering::Release);
    }

    pub(crate) fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    pub(crate) fn note_unpresented(&self) {
        #[cfg(feature = "d3d11")]
        self.last_unpresented_qpc
            .store(gpui_d3d11::present_stats::qpc_now(), Ordering::Release);
    }

    pub(crate) fn wait(&self, stopped: &AtomicBool, device_notifications: bool) -> bool {
        let mut pending = self.pending.lock();
        while !*pending && !stopped.load(Ordering::Acquire) {
            if device_notifications {
                self.changed.wait(&mut pending);
            } else if self
                .changed
                .wait_for(&mut pending, Duration::from_secs(1))
                .timed_out()
            {
                // Keep recovery available if Windows cannot register a device notification.
                break;
            }
        }
        if stopped.load(Ordering::Acquire) {
            return false;
        }
        *pending = false;
        true
    }
}

pub(crate) struct FrameRequest {
    pending: AtomicBool,
    wake: Arc<FrameWake>,
}

impl FrameRequest {
    pub(crate) fn new(wake: Arc<FrameWake>) -> Self {
        Self {
            pending: AtomicBool::new(false),
            wake,
        }
    }

    pub(crate) fn request(&self) {
        if self.wake.is_in_flight() {
            self.wake.note_unpresented();
        }
        // A request already pending has woken the worker, which has yet to take it.
        if !self.pending.swap(true, Ordering::AcqRel) {
            self.wake.request();
        }
    }

    /// Starts scheduling after the window is added to the worker's tracked list.
    pub(crate) fn start(&self) {
        // A creation-time request may have woken the worker before registration.
        self.pending.store(true, Ordering::Release);
        self.wake.request();
    }

    pub(crate) fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }
}

/// The VSync worker's side of the schedule: its wake, and the device-removal registration
/// that lets it sleep without polling for device loss.
pub(crate) struct Worker {
    wake: Arc<FrameWake>,
    device_wake: Option<DeviceWake>,
}

impl Worker {
    pub(crate) fn new(wake: Arc<FrameWake>, device: &ID3D11Device) -> Self {
        let device_wake = DeviceWake::start(device, &wake);
        Self { wake, device_wake }
    }

    pub(crate) fn wait(&self, stopped: &AtomicBool) -> bool {
        self.wake.wait(stopped, self.device_wake.is_some())
    }

    /// Registers for removal of the device that replaced a lost one.
    pub(crate) fn watch(&mut self, device: &ID3D11Device) {
        self.device_wake = DeviceWake::start(device, &self.wake);
    }

    /// After the session's device monitor ran: registers for removal of the device it
    /// recreated, if it recreated one.
    pub(crate) fn watch_recovered(&mut self, device: &WatchedDevice) {
        if let Some(recovered) = device.0.lock().1.take() {
            self.watch(&recovered);
        }
    }
}

/// The device the VSync worker registers for removal: the session's device, and the one
/// zed#67885's device monitor recreated after a loss, until the worker takes it.
#[derive(Clone)]
pub(crate) struct WatchedDevice(Arc<parking_lot::Mutex<(ID3D11Device, Option<ID3D11Device>)>>);

impl WatchedDevice {
    pub(crate) fn new(graphics: &crate::graphics::GraphicsSession) -> Self {
        let device = gpui_d3d11::fast::device(graphics);
        Self(Arc::new(parking_lot::Mutex::new((device, None))))
    }

    /// Called from the device monitor's recovery callback with the new session snapshot.
    pub(crate) fn recovered(&self, graphics: &crate::graphics::GraphicsSession) {
        let device = gpui_d3d11::fast::device(graphics);
        let mut watched = self.0.lock();
        watched.0 = device.clone();
        watched.1 = Some(device);
    }

    pub(crate) fn device(&self) -> ID3D11Device {
        self.0.lock().0.clone()
    }
}

pub(crate) fn frame_wake(coordinator: &DrawCoordinator) -> Arc<FrameWake> {
    coordinator.fast_frame_wake.clone()
}

/// Takes a window's pending request; the worker redraws only windows that asked for a frame.
pub(crate) fn take_request(hwnd: HWND, request: &FrameRequest) -> bool {
    #[cfg(test)]
    crate::fast::native_tests::before_frame_request(hwnd);
    // The main thread may destroy a window while the VSync thread still holds its handle;
    // skip it instead of letting the caller call RedrawWindow on an invalid HWND.
    request.take() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

pub(crate) fn clear_in_flight(coordinator: &DrawCoordinator) {
    coordinator.fast_frame_wake.clear_in_flight();
}

/// Whether the VSync worker should sleep in `DwmFlush()` before invalidating.
/// Idle inputs after a VBlank has already elapsed since the last present draw
/// immediately; follow-up frames within the same refresh still wait for VSync.
#[cfg(feature = "d3d11")]
pub(crate) fn should_wait_for_vsync(
    frame_in_flight: bool,
    last_present_qpc: i64,
    now_qpc: i64,
    dwm: Option<gpui_d3d11::present_stats::DwmTiming>,
    fallback_period_qpc: i64,
) -> bool {
    if frame_in_flight {
        return true;
    }
    if last_present_qpc <= 0 {
        return false;
    }
    if let Some(t) = dwm
        && t.vblank_qpc > 0
        && t.refresh_period_qpc > 0
    {
        return last_present_qpc >= t.vblank_qpc;
    }
    now_qpc.saturating_sub(last_present_qpc) < fallback_period_qpc
}

/// Waits for the VSync that paces the next frame on the VSync worker thread.
///
/// Marklore patch: when woken from idle (no paint in flight and a DWM VBlank
/// has already elapsed since the last present), draws at once instead of
/// waiting up to a full refresh in `DwmFlush()`, while keeping active glides
/// and animations paced 1:1 with `DwmFlush()`.
#[cfg(feature = "d3d11")]
pub(crate) fn next(
    vsync: &crate::vsync::VSyncProvider,
    wake: &FrameWake,
    fallback_period_qpc: i64,
) -> (gpui::FrameRequestSource, bool) {
    // Read first: a draw notes its request before it stops being in flight.
    let in_flight = wake.is_in_flight();
    let last_frame_qpc = gpui_d3d11::present_stats::last_present_qpc()
        .max(wake.last_unpresented_qpc.load(Ordering::Acquire));
    let wait_vsync = should_wait_for_vsync(
        in_flight,
        last_frame_qpc,
        gpui_d3d11::present_stats::qpc_now(),
        gpui_d3d11::present_stats::dwm_timing(),
        fallback_period_qpc,
    );
    let source = if wait_vsync {
        vsync.wait_for_vsync()
    } else {
        gpui::FrameRequestSource::LocalSchedule
    };
    (source, wait_vsync)
}

#[cfg(not(feature = "d3d11"))]
pub(crate) fn next(
    vsync: &crate::vsync::VSyncProvider,
    _wake: &FrameWake,
    _fallback_period_qpc: i64,
) -> (gpui::FrameRequestSource, bool) {
    (vsync.wait_for_vsync(), true)
}

pub(crate) fn stop_vsync(stop: Arc<AtomicBool>, coordinator: &DrawCoordinator) {
    // Joining here would deadlock a worker sending a synchronous window message.
    stop.store(true, Ordering::Release);
    coordinator.fast_frame_wake.request();
}

pub(crate) fn new_request(coordinator: &DrawCoordinator) -> Arc<FrameRequest> {
    Arc::new(FrameRequest::new(coordinator.fast_frame_wake.clone()))
}

pub(crate) fn frame_waker(window: &WindowsWindow) -> Option<Rc<dyn Fn()>> {
    let request = window.state.fast_frame_request.clone();
    Some(Rc::new(move || request.request()))
}

pub(crate) fn schedule_frame(window: &WindowsWindow) {
    window.state.fast_frame_request.request();
}

pub(crate) fn on_input(
    window: &WindowsWindow,
    mut callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>,
) {
    #[cfg(test)]
    let hwnd = gpui::PlatformWindow::get_raw_handle(window).0 as usize;
    window
        .state
        .callbacks
        .input
        .set(Some(Box::new(move |event| {
            #[cfg(test)]
            crate::fast::native_tests::input(hwnd);
            let result = callback(event);
            result
        })));
}

pub(crate) fn defer_draw(window: &WindowsWindowInner, handle: HWND) {
    // Validate nested paints now and retry at VSync instead of spinning a modal message loop.
    validate_current_paint(handle);
    window.state.fast_frame_request.request();
}

pub(crate) fn validate_current_paint(handle: HWND) {
    // Retire only the current paint, before callbacks can request another one.
    // A trailing ValidateRect would also erase a concurrent worker invalidation.
    unsafe {
        ValidateRect(Some(handle), None).ok().log_err();
    }
}

/// Keeps Direct Manipulation updating while a touchpad gesture may be in progress.
pub(crate) struct ManipulationFrames {
    request: Arc<FrameRequest>,
    contact_at: Cell<Option<Instant>>,
}

impl ManipulationFrames {
    pub(crate) fn new(request: Arc<FrameRequest>) -> Self {
        Self {
            request,
            contact_at: Cell::new(None),
        }
    }

    pub(crate) fn contact(&self) {
        self.contact_at.set(Some(Instant::now()));
        self.request.request();
    }
}

pub(crate) fn update_manipulation(handler: &DirectManipulationHandler) {
    let frames = &handler.fast_manipulation;
    unsafe {
        handler.update_manager.Update(None).log_err();
        let running = handler.viewport.GetStatus().is_ok_and(|status| {
            status == DIRECTMANIPULATION_RUNNING || status == DIRECTMANIPULATION_INERTIA
        });
        if running {
            frames.contact_at.set(None);
        }
        // Direct Manipulation consumes a contact's pointer messages, so until the gesture
        // starts nothing else requests the frames that run Update.
        let contact = frames
            .contact_at
            .get()
            .is_some_and(|at| at.elapsed() < CONTACT_POLL);
        if running || contact {
            frames.request.request();
        } else {
            frames.contact_at.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameRequest, FrameWake};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    #[test]
    fn window_registration_schedules_initial_frame() {
        for (requested, consumed) in [(false, false), (true, false), (true, true)] {
            let wake = Arc::new(FrameWake::default());
            let request = FrameRequest::new(wake.clone());
            if requested {
                request.request();
                assert!(wake.wait(&AtomicBool::new(false), true));
            }
            if consumed {
                assert!(request.take());
            }
            request.start();
            assert!(*wake.pending.lock());
            assert!(wake.wait(&AtomicBool::new(false), true));
            assert!(request.take());
            assert!(!request.take());
            assert!(!*wake.pending.lock());
        }
    }

    #[test]
    fn requests_coalesce_without_invalidating_other_windows() {
        let wake = Arc::new(FrameWake::default());
        let first = FrameRequest::new(wake.clone());
        let second = FrameRequest::new(wake.clone());
        first.request();
        first.request();
        assert!(first.take());
        assert!(!first.take());
        assert!(!second.take());
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(!*wake.pending.lock());
    }

    #[test]
    fn stop_wakes_a_sleeping_worker() {
        let wake = Arc::new(FrameWake::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let wake = wake.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                tx.send(wake.wait(&stop, true)).unwrap();
            })
        };
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        stop.store(true, Ordering::Release);
        wake.request();
        assert!(!rx.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn replacement_worker_cannot_consume_the_old_workers_stop() {
        let wake = Arc::new(FrameWake::default());
        let old_stop = Arc::new(AtomicBool::new(false));
        let new_stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let workers = [(true, old_stop.clone()), (false, new_stop)].map(|(old, stop)| {
            let wake = wake.clone();
            let tx = tx.clone();
            thread::spawn(move || {
                tx.send((old, wake.wait(&stop, true))).unwrap();
            })
        });
        old_stop.store(true, Ordering::Release);
        wake.request();
        let mut results = [
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ];
        results.sort_by_key(|(old, _)| *old);
        assert_eq!(results, [(false, true), (true, false)]);
        for worker in workers {
            worker.join().unwrap();
        }
    }

    #[cfg(feature = "d3d11")]
    #[test]
    fn immediate_from_idle_skips_vsync_wait_only_when_past_vblank() {
        use super::should_wait_for_vsync;
        use gpui_d3d11::present_stats::DwmTiming;

        let dwm = Some(DwmTiming {
            refresh_count: 100,
            vblank_qpc: 1_000_000,
            refresh_period_qpc: 166_667,
        });
        assert!(!should_wait_for_vsync(false, 0, 1_050_000, dwm, 166_667));
        assert!(should_wait_for_vsync(true, 900_000, 1_050_000, dwm, 166_667));
        assert!(!should_wait_for_vsync(false, 999_000, 1_050_000, dwm, 166_667));
        assert!(should_wait_for_vsync(false, 1_000_500, 1_050_000, dwm, 166_667));
        assert!(!should_wait_for_vsync(false, 800_000, 1_000_000, None, 166_667));
        assert!(should_wait_for_vsync(false, 900_000, 1_000_000, None, 166_667));
    }

    #[cfg(feature = "d3d11")]
    #[test]
    fn only_a_frame_in_flight_that_asks_again_is_noted_without_a_present() {
        let wake = Arc::new(FrameWake::default());
        let request = FrameRequest::new(wake.clone());
        let noted = || wake.last_unpresented_qpc.load(Ordering::Acquire);

        request.request();
        assert_eq!(noted(), 0);

        // The request is still pending, as when an empty draw asks again.
        wake.mark_in_flight();
        request.request();
        wake.clear_in_flight();
        assert!(noted() > 0);
    }
}
